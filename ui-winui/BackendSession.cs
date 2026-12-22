using System.Diagnostics;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;

namespace ParsRustUI;

public sealed record DiscoveredHost(string Instance, string Addr);

public sealed record MonitorInfo(int Index, string Name, int Width, int Height, bool Primary);

/// Owns one Rust client process (--frame-pipe + --input-stdin) and the
/// named-pipe connection that streams decoded RGBA frames to the UI.
/// All protocol/streaming logic stays in the Rust backend.
public sealed class BackendSession : IDisposable
{
    private Process? _proc;
    private volatile string? _lastErrorLine;
    private StreamWriter? _stdin;
    private readonly object _stdinLock = new();
    private CancellationTokenSource? _cts;
    private NamedPipeClientStream? _pipe;

    /// seq, width, height, RGBA bytes (raised on the pipe reader thread).
    public event Action<uint, int, int, byte[]>? FrameReceived;
    /// Remote cursor state JSON forwarded from host (visible + shape).
    public event Action<bool, string>? CursorReceived;
    /// Host monitor list JSON ({current, monitors:[...]}) for the viewer switcher.
    public event Action<string>? MonitorsReceived;
    /// Clipboard text received from the host (PARSRUST_CLIPBOARD line).
    public event Action<string>? ClipboardReceived;
    /// File-transfer JSON from the host (PARSRUST_FILE line: begin/chunk/end).
    public event Action<string>? FileReceived;
    /// Stream stats JSON from the host (PARSRUST_STATS line).
    public event Action<string>? StatsReceived;
    /// Raised when the pipe/backend goes away (not on intentional Stop()).
    public event Action<string>? SessionEnded;
    /// Backend stdout/stderr lines (diagnostics).
    public event Action<string>? LogLine;

    public static string ResolveBackendPath()
    {
        var env = Environment.GetEnvironmentVariable("PARSRUST_BACKEND");
        if (!string.IsNullOrWhiteSpace(env) && File.Exists(env)) return env;

        var baseDir = AppContext.BaseDirectory;
        var candidates = new[]
        {
            Path.Combine(baseDir, "ParsRust.exe"),
            Path.Combine(baseDir, "parsrust.exe"),
            // bin/x64/Release/net10.0-windows10.0.26100.0 -> repo root (dev layout)
            Path.GetFullPath(Path.Combine(baseDir, "..", "..", "..", "..", "..", "..", "ParsRust.exe")),
            Path.GetFullPath(Path.Combine(baseDir, "..", "..", "..", "..", "ParsRust.exe")),
            @"E:\VS\Parsrust\ParsRust.exe",
        };
        foreach (var c in candidates)
        {
            if (File.Exists(c)) return c;
        }
        return "ParsRust.exe";
    }

    public static async Task<List<DiscoveredHost>> DiscoverAsync(CancellationToken ct = default)
    {
        var backend = ResolveBackendPath();
        var psi = new ProcessStartInfo(backend)
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true,
            StandardOutputEncoding = Encoding.UTF8,
        };
        psi.ArgumentList.Add("discover-json");
        psi.ArgumentList.Add("--timeout-ms");
        psi.ArgumentList.Add("4000");
        using var proc = Process.Start(psi)
            ?? throw new InvalidOperationException($"Backend nicht gestartet: {backend}");
        var stdout = await proc.StandardOutput.ReadToEndAsync(ct).ConfigureAwait(false);
        await proc.WaitForExitAsync(ct).ConfigureAwait(false);
        var result = new List<DiscoveredHost>();
        using var doc = JsonDocument.Parse(string.IsNullOrWhiteSpace(stdout) ? "[]" : stdout);
        foreach (var el in doc.RootElement.EnumerateArray())
        {
            var instance = el.TryGetProperty("instance", out var i) ? i.GetString() ?? "" : "";
            var addr = el.TryGetProperty("addr", out var a) ? a.GetString() ?? "" : "";
            result.Add(new DiscoveredHost(instance, addr));
        }
        return result;
    }

    public static async Task<List<MonitorInfo>> ListMonitorsAsync(CancellationToken ct = default)
    {
        var backend = ResolveBackendPath();
        var psi = new ProcessStartInfo(backend)
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true,
            StandardOutputEncoding = Encoding.UTF8,
        };
        psi.ArgumentList.Add("monitors-json");
        using var proc = Process.Start(psi)
            ?? throw new InvalidOperationException($"Backend nicht gestartet: {backend}");
        var stdout = await proc.StandardOutput.ReadToEndAsync(ct).ConfigureAwait(false);
        await proc.WaitForExitAsync(ct).ConfigureAwait(false);
        var result = new List<MonitorInfo>();
        using var doc = JsonDocument.Parse(string.IsNullOrWhiteSpace(stdout) ? "[]" : stdout);
        foreach (var el in doc.RootElement.EnumerateArray())
        {
            var index = el.TryGetProperty("index", out var i) ? i.GetInt32() : 0;
            var name = el.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "";
            var width = el.TryGetProperty("width", out var w) ? w.GetInt32() : 0;
            var height = el.TryGetProperty("height", out var h) ? h.GetInt32() : 0;
            var primary = el.TryGetProperty("primary", out var p) && p.GetBoolean();
            result.Add(new MonitorInfo(index, name, width, height, primary));
        }
        return result;
    }

    public void StartClient(string host, string pin, int fps, int bitrateMbps, bool audio, bool protoV2,
                            string? relayServer = null, string? relayCode = null, bool mic = false)
    {
        var backend = ResolveBackendPath();
        var pipeName = $"parsrust-ui-{Environment.ProcessId}";
        var psi = new ProcessStartInfo(backend)
        {
            UseShellExecute = false,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true,
            StandardInputEncoding = new UTF8Encoding(false),
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        psi.ArgumentList.Add("client");
        if (!string.IsNullOrWhiteSpace(relayServer) && !string.IsNullOrWhiteSpace(relayCode))
        {
            psi.ArgumentList.Add("--relay"); psi.ArgumentList.Add(relayServer.Trim());
            psi.ArgumentList.Add("--relay-code"); psi.ArgumentList.Add(relayCode.Trim());
        }
        else
        {
            psi.ArgumentList.Add("--host"); psi.ArgumentList.Add(host);
        }
        psi.ArgumentList.Add("--pin"); psi.ArgumentList.Add(pin);
        psi.ArgumentList.Add("--fps"); psi.ArgumentList.Add(fps.ToString());
        psi.ArgumentList.Add("--bitrate-mbps"); psi.ArgumentList.Add(bitrateMbps.ToString());
        if (!audio) psi.ArgumentList.Add("--no-audio");
        if (!protoV2) psi.ArgumentList.Add("--no-proto-v2");
        if (mic) psi.ArgumentList.Add("--mic");
        psi.ArgumentList.Add("--accept-host-key");
        psi.ArgumentList.Add("--frame-pipe"); psi.ArgumentList.Add(pipeName);
        psi.ArgumentList.Add("--input-stdin");

        _proc = Process.Start(psi)
            ?? throw new InvalidOperationException($"Backend nicht gestartet: {backend}");
        LogLine?.Invoke($"backend started pid={_proc.Id} pipe={pipeName}");
        _stdin = new StreamWriter(_proc.StandardInput.BaseStream, new UTF8Encoding(false))
        {
            AutoFlush = true,
        };
        _cts = new CancellationTokenSource();
        var ct = _cts.Token;

        _ = Task.Run(async () =>
        {
            try
            {
                string? line;
                while ((line = await _proc.StandardOutput.ReadLineAsync(ct).ConfigureAwait(false)) != null)
                {
                    if (line.StartsWith("PARSRUST_STATS:", StringComparison.Ordinal))
                    {
                        LogLine?.Invoke(line);
                        StatsReceived?.Invoke(line["PARSRUST_STATS:".Length..]);
                        continue;
                    }
                    if (line.StartsWith("PARSRUST_FILE:", StringComparison.Ordinal))
                    {
                        FileReceived?.Invoke(line["PARSRUST_FILE:".Length..]);
                        continue;
                    }
                    if (line.StartsWith("PARSRUST_CLIPBOARD:", StringComparison.Ordinal))
                    {
                        var json = line["PARSRUST_CLIPBOARD:".Length..];
                        try
                        {
                            using var doc = JsonDocument.Parse(json);
                            var text = doc.RootElement.TryGetProperty("text", out var t)
                                ? t.GetString() ?? "" : "";
                            ClipboardReceived?.Invoke(text);
                        }
                        catch { }
                        continue;
                    }
                    if (line.StartsWith("PARSRUST_MONITORS:", StringComparison.Ordinal))
                    {
                        MonitorsReceived?.Invoke(line["PARSRUST_MONITORS:".Length..]);
                        continue;
                    }
                    if (line.StartsWith("PARSRUST_CURSOR:", StringComparison.Ordinal))
                    {
                        var json = line["PARSRUST_CURSOR:".Length..];
                        try
                        {
                            using var doc = JsonDocument.Parse(json);
                            var visible = !doc.RootElement.TryGetProperty("visible", out var v) || v.GetBoolean();
                            var shapeJson = doc.RootElement.TryGetProperty("shape", out var s) ? s.GetRawText() : "{}";
                            CursorReceived?.Invoke(visible, shapeJson);
                        }
                        catch { }
                        continue;
                    }
                    if (line.Contains("Fehler") || line.Contains("lehnt ab"))
                        _lastErrorLine = line;
                    LogLine?.Invoke(line);
                }
            }
            catch { /* pipe/process going away */ }
        }, ct);
        _ = Task.Run(async () =>
        {
            try
            {
                string? line;
                while ((line = await _proc.StandardError.ReadLineAsync(ct).ConfigureAwait(false)) != null)
                {
                    if (line.Contains("Fehler") || line.Contains("lehnt ab"))
                        _lastErrorLine = line;
                    LogLine?.Invoke(line);
                }
            }
            catch { /* pipe/process going away */ }
        }, ct);
        // Process-exit watcher: surfaces backend failures (wrong PIN, host
        // unreachable, ...) in the UI instead of hanging on "Verbinde ...".
        _ = Task.Run(async () =>
        {
            try
            {
                await _proc.WaitForExitAsync(ct).ConfigureAwait(false);
                if (ct.IsCancellationRequested) return;
                // Give the output readers a moment to deliver the final
                // error line (e.g. "Fehler: Host lehnt ab: Falsche PIN").
                await Task.Delay(350, ct).ConfigureAwait(false);
                if (ct.IsCancellationRequested) return;
                SessionEnded?.Invoke(_lastErrorLine
                    ?? $"Das Backend wurde beendet (Code {_proc.ExitCode}).");
            }
            catch (OperationCanceledException) { }
            catch { }
        }, ct);
        _ = Task.Run(() => PipeLoop(pipeName, ct), ct);
    }

    private void PipeLoop(string pipeName, CancellationToken ct)
    {
        try
        {
            LogLine?.Invoke($"pipe: waiting for {pipeName}");
            NamedPipeClientStream? pipe = null;
            // The Rust side creates the pipe after the TCP welcome; retry
            // with a fresh client stream per attempt (a failed connect
            // leaves the stream unusable).
            for (var i = 0; i < 200 && !ct.IsCancellationRequested && pipe == null; i++)
            {
                if (_proc?.HasExited == true) return; // watcher reports the error
                var attempt = new NamedPipeClientStream(".", pipeName, PipeDirection.In,
                    PipeOptions.Asynchronous);
                try
                {
                    attempt.ConnectAsync(250, ct).GetAwaiter().GetResult();
                    pipe = attempt;
                }
                catch (OperationCanceledException) { attempt.Dispose(); return; }
                catch (TimeoutException) { attempt.Dispose(); }
                catch (IOException) { attempt.Dispose(); Thread.Sleep(50); }
            }
            if (pipe == null) return;
            _pipe = pipe;
            LogLine?.Invoke("pipe: connected");

            var header = new byte[12];
            var firstFrame = true;
            while (!ct.IsCancellationRequested)
            {
                pipe.ReadExactly(header);
                uint seq = BitConverter.ToUInt32(header, 0);
                int w = BitConverter.ToUInt16(header, 4);
                int h = BitConverter.ToUInt16(header, 6);
                uint len = BitConverter.ToUInt32(header, 8);
                if (len != (uint)(w * h * 4)) break;
                var payload = new byte[len];
                pipe.ReadExactly(payload);
                if (firstFrame)
                {
                    firstFrame = false;
                    LogLine?.Invoke($"pipe: first frame seq={seq} {w}x{h}");
                }
                FrameReceived?.Invoke(seq, w, h, payload);
            }
        }
        catch (OperationCanceledException) { return; }
        catch (Exception e)
        {
            if (!ct.IsCancellationRequested)
                SessionEnded?.Invoke($"Video-Verbindung beendet: {e.Message}");
            return;
        }
        if (!ct.IsCancellationRequested)
            SessionEnded?.Invoke("Die Verbindung zum Host wurde beendet.");
    }

    /// Send one input event as a JSON line (wire InputEvent format).
    public void SendInput(string jsonLine)
    {
        lock (_stdinLock)
        {
            try { _stdin?.WriteLine(jsonLine); }
            catch { /* backend gone */ }
        }
    }

    public void Stop()
    {
        try { _cts?.Cancel(); } catch { }
        try { _pipe?.Dispose(); } catch { }
        _pipe = null;
        try { _stdin?.Dispose(); } catch { }
        _stdin = null;
        try
        {
            if (_proc is { HasExited: false })
                _proc.Kill(entireProcessTree: true);
        }
        catch { }
        try { _proc?.Dispose(); } catch { }
        _proc = null;
        try { _cts?.Dispose(); } catch { }
        _cts = null;
    }

    public void Dispose() => Stop();
}
