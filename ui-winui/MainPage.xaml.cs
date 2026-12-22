using System.Diagnostics;
using System.Globalization;
using System.Text;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;
using Windows.System;
using Windows.UI.Core;
using System.Runtime.InteropServices;

namespace ParsRustUI;

public sealed partial class MainPage : Page
{
    private BackendSession? _session;
    private Process? _hostProc;
    private StreamWriter? _hostStdin;
    private SoftwareBitmapSource? _sbsA;
    private SoftwareBitmapSource? _sbsB;
    private bool _frontIsB;
    private int _fw, _fh;
    private bool _inViewer;
    private float _lastNx = -1, _lastNy = -1;
    private bool _settingsLoaded;
    private bool _cursorInsideViewer;
    private bool _remoteCursorVisible = true;
    private bool _hasCustomCursor;
    private double _cursorX, _cursorY;
    private int _cursorHotX, _cursorHotY;
    private SoftwareBitmapSource? _cursorSbs;
    private Updater.UpdateInfo? _pendingUpdate;
    private string? _downloadedMsi;
    private readonly Dictionary<string, (FileStream Stream, long Received)> _recvFiles =
        new(StringComparer.OrdinalIgnoreCase);
    private bool _applyingMonitors;
    private DispatcherTimer? _clipTimer;
    private string? _lastClipboardText;
    private bool _clipPollBusy;
    private bool _localCursorHidden;
    private long _lastStatsBytes = -1;
    private DateTime _lastStatsAt = DateTime.MinValue;
    private bool _intentionalDisconnect;
    private bool _everConnected;
    private int _reconnectAttempts;
    private string? _lastHost;
    private string? _lastPin;
    private string? _lastRelaySrv;
    private string? _lastRelayCode;
    private int _lastViewerFpsSent = -1;
    private int _lastViewerBitrateSent = -1;

    private static string SettingsPath => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "ParsRust",
        "ui-settings.json");

    private sealed class UiSettings
    {
        public bool RelayEnabled { get; set; }
        public string RelayServer { get; set; } = "";
        public string RelayCode { get; set; } = "";
        public bool PinRequired { get; set; }
        public bool AllMonitors { get; set; }
        public bool MicEnabled { get; set; }
    }

    public MainPage()
    {
        InitializeComponent();
        _clipTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(1) };
        _clipTimer.Tick += ClipTimer_Tick;
        LoadSettings();
        Loaded += MainPage_Loaded;
        Unloaded += (_, _) =>
        {
            _session?.Dispose();
            _session = null;
            StopHostProcess();
        };
    }

    private void LoadSettings()
    {
        try
        {
            if (File.Exists(SettingsPath))
            {
                var s = JsonSerializer.Deserialize<UiSettings>(File.ReadAllText(SettingsPath));
                if (s != null)
                {
                    ToggleRelay.IsOn = s.RelayEnabled;
                    InputRelayServer.Text = s.RelayServer ?? "";
                    InputRelayCode.Text = s.RelayCode ?? "";
                    TogglePin.IsOn = s.PinRequired;
                    ToggleAllMonitors.IsOn = s.AllMonitors;
                    ToggleMic.IsOn = s.MicEnabled;
                }
            }
        }
        catch { }
        _settingsLoaded = true;
        UpdateRelayHint();
    }

    private void SaveSettings()
    {
        if (!_settingsLoaded) return;
        try
        {
            var dir = Path.GetDirectoryName(SettingsPath);
            if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
            var s = new UiSettings
            {
                RelayEnabled = ToggleRelay.IsOn,
                RelayServer = InputRelayServer.Text.Trim(),
                RelayCode = InputRelayCode.Text.Trim(),
                PinRequired = TogglePin.IsOn,
                AllMonitors = ToggleAllMonitors.IsOn,
                MicEnabled = ToggleMic.IsOn,
            };
            File.WriteAllText(SettingsPath, JsonSerializer.Serialize(s));
        }
        catch { }
    }

    private (string? Server, string? Code) GetActiveRelay()
    {
        if (!ToggleRelay.IsOn) return (null, null);
        var srv = InputRelayServer.Text.Trim();
        var code = InputRelayCode.Text.Trim();
        if (string.IsNullOrEmpty(srv) || string.IsNullOrEmpty(code)) return (null, null);
        return (srv, code);
    }

    private void UpdateRelayHint()
    {
        if (TxtRelayHint == null) return;
        if (ToggleRelay.IsOn)
        {
            var (srv, code) = GetActiveRelay();
            if (srv != null && code != null)
            {
                TxtRelayHint.Text = $"Relay aktiv: {srv} (Code {code})";
                TxtRelayHint.Visibility = Visibility.Visible;
            }
            else
            {
                TxtRelayHint.Text = "Relay aktiv — bitte Server (IP:Port) und Code unter Einstellungen eintragen.";
                TxtRelayHint.Visibility = Visibility.Visible;
            }
        }
        else
        {
            TxtRelayHint.Visibility = Visibility.Collapsed;
        }
    }

    private void RelaySetting_Changed(object sender, RoutedEventArgs e)
    {
        if (!_settingsLoaded) return;
        SaveSettings();
        UpdateRelayHint();
    }

    private void PinSetting_Changed(object sender, RoutedEventArgs e)
    {
        if (!_settingsLoaded) return;
        SaveSettings();
    }

    private void AllMonitorsSetting_Changed(object sender, RoutedEventArgs e)
    {
        if (!_settingsLoaded) return;
        SaveSettings();
    }

    private void MicSetting_Changed(object sender, RoutedEventArgs e)
    {
        if (!_settingsLoaded) return;
        SaveSettings();
    }

    private void RelayText_Changed(object sender, TextChangedEventArgs e)
    {
        if (!_settingsLoaded) return;
        SaveSettings();
        UpdateRelayHint();
    }

    private async void MainPage_Loaded(object sender, RoutedEventArgs e)
    {
        await LoadMonitorsAsync();
        await RefreshHostsAsync();
        _ = DelayedCheckAsync();
    }

    private bool _startupUpdateCheckDone;

    private async Task DelayedCheckAsync()
    {
        if (_startupUpdateCheckDone) return;
        _startupUpdateCheckDone = true;
        try { await Task.Delay(3000); } catch { }
        await CheckForUpdatesAsync(silent: true);
    }

    private async Task CheckForUpdatesAsync(bool silent)
    {
        try
        {
            AppendLog("[updater] pruefe GitHub Releases …");
            var info = await Updater.CheckAsync();
            if (info == null)
            {
                AppendLog("[updater] keine neue Version");
                if (!silent)
                {
                    UpdateBar.Severity = InfoBarSeverity.Informational;
                    UpdateBar.Title = "Keine neue Version";
                    UpdateBar.Message = $"ParsRust {Updater.CurrentVersion()} ist aktuell.";
                    UpdateBar.IsOpen = true;
                }
                return;
            }
            _pendingUpdate = info;
            UpdateBar.Severity = InfoBarSeverity.Success;
            UpdateBar.Title = $"Neue Version {info.Version} verfügbar";
            UpdateBar.Message = $"ParsRust {info.Version} ist auf GitHub erschienen. Jetzt aktualisieren?";
            UpdateBar.IsOpen = true;
            AppendLog($"[updater] neue Version {info.Version} gefunden");
        }
        catch (Exception ex)
        {
            AppendLog($"[updater] Pruefung fehlgeschlagen: {ex.Message}");
            if (!silent) ShowError("Update-Prüfung fehlgeschlagen", ex.Message);
        }
    }

    private void BtnCheckUpdates_Click(object sender, RoutedEventArgs e)
        => _ = CheckForUpdatesAsync(silent: false);

    private async void BtnInstallUpdate_Click(object sender, RoutedEventArgs e)
    {
        var info = _pendingUpdate;
        if (info == null) return;
        BtnInstallUpdate.IsEnabled = false;
        try
        {
            UpdateBar.Message = $"Lade Update {info.Version} …";
            var progress = new Progress<int>(pct =>
            {
                UpdateBar.Message = $"Lade Update {info.Version} … {pct}%";
            });
            var path = await Updater.DownloadAsync(info, progress);
            _downloadedMsi = path;
            var len = new FileInfo(path).Length;
            AppendLog($"[updater] MSI heruntergeladen: {path} ({len} Byte, erwartet {info.Size})");
            if (info.Size > 0 && len != info.Size)
                throw new InvalidOperationException(
                    $"Download unvollstaendig: {len} statt {info.Size} Byte.");
            if (Updater.IsDryRun)
            {
                UpdateBar.Message = $"[DryRun] MSI heruntergeladen: {path} ({len} Byte) – Installation uebersprungen.";
                AppendLog("[updater] DryRun: Installation uebersprungen");
                return;
            }
            UpdateBar.Message = "Installiere Update … Bitte ggf. UAC bestätigen. Die App startet neu.";
            Process.Start(new ProcessStartInfo("msiexec.exe", $"/i \"{path}\" /passive /norestart")
            {
                UseShellExecute = true,
            });
            await Task.Delay(1500);
            Application.Current.Exit();
        }
        catch (Exception ex)
        {
            AppendLog($"[updater] Update fehlgeschlagen: {ex}");
            ShowError("Update fehlgeschlagen", ex.Message);
            BtnInstallUpdate.IsEnabled = true;
        }
    }

    private async Task LoadMonitorsAsync()
    {
        try
        {
            var monitors = await BackendSession.ListMonitorsAsync();
            if (monitors.Count == 0) return;
            CmbMonitor.Items.Clear();
            MonitorInfo? primary = null;
            foreach (var m in monitors)
            {
                var item = new ComboBoxItem
                {
                    Content = $"Monitor {m.Index + 1}: {m.Name} ({m.Width}×{m.Height})" +
                              (m.Primary ? " • primär" : ""),
                    Tag = m.Index.ToString(),
                };
                CmbMonitor.Items.Add(item);
                if (m.Primary) primary = m;
            }
            if (primary != null)
            {
                for (var i = 0; i < CmbMonitor.Items.Count; i++)
                {
                    if (CmbMonitor.Items[i] is ComboBoxItem ci &&
                        ci.Tag as string == primary.Index.ToString())
                    {
                        CmbMonitor.SelectedIndex = i;
                        break;
                    }
                }
            }
            else if (CmbMonitor.Items.Count > 0)
            {
                CmbMonitor.SelectedIndex = 0;
            }
        }
        catch
        {
            // Backend not (yet) available — keep the default entry.
        }
    }

    private async Task RefreshHostsAsync()
    {
        TxtStatus.Text = "Suche Hosts im LAN …";
        try
        {
            var hosts = await BackendSession.DiscoverAsync();
            HostList.ItemsSource = hosts;
            if (hosts.Count > 0)
            {
                HostList.SelectedIndex = 0;
                InputHost.Text = hosts[0].Addr;
                TxtNoHosts.Visibility = Visibility.Collapsed;
                TxtStatus.Text = $"{hosts.Count} Host(s) gefunden";
            }
            else
            {
                TxtNoHosts.Visibility = Visibility.Visible;
                TxtStatus.Text = "Keine Hosts gefunden — IP manuell eintragen.";
            }
        }
        catch (Exception ex)
        {
            TxtStatus.Text = "Backend (ParsRust.exe) nicht gefunden.";
            ShowError("Discovery fehlgeschlagen", ex.Message);
        }
    }

    private async void BtnRefreshHosts_Click(object sender, RoutedEventArgs e)
        => await RefreshHostsAsync();

    // ---------------- Host-Modus (diesen PC freigeben) ----------------

    private void SetHostUiRunning(bool running)
    {
        BtnStartHost.IsEnabled = !running;
        BtnStopHost.IsEnabled = running;
    }

    private void StopHostProcess()
    {
        var stdin = _hostStdin;
        _hostStdin = null;
        try { stdin?.Dispose(); } catch { }
        var proc = _hostProc;
        _hostProc = null;
        try
        {
            if (proc is { HasExited: false })
                proc.Kill(entireProcessTree: true);
        }
        catch { }
        try { proc?.Dispose(); } catch { }
        ApprovalBar.IsOpen = false;
    }

    private void RespondApproval(bool accept)
    {
        ApprovalBar.IsOpen = false;
        try
        {
            _hostStdin?.WriteLine(accept ? "y" : "n");
            _hostStdin?.Flush();
            TxtHostStatus.Text = accept ? "Verbindung angenommen …" : "Verbindung abgelehnt.";
        }
        catch { }
    }

    private void BtnApproveHost_Click(object sender, RoutedEventArgs e) => RespondApproval(true);
    private void BtnDenyHost_Click(object sender, RoutedEventArgs e) => RespondApproval(false);

    private void BtnStartHost_Click(object sender, RoutedEventArgs e)
    {
        if (_hostProc is { HasExited: false }) return;
        try
        {
            var psi = new ProcessStartInfo(BackendSession.ResolveBackendPath())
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
            psi.ArgumentList.Add("host");
            psi.ArgumentList.Add("--fps");
            psi.ArgumentList.Add(((int)FpsSlider.Value).ToString());
            psi.ArgumentList.Add("--bitrate-mbps");
            psi.ArgumentList.Add(((int)BitrateSlider.Value).ToString());
            if (!ToggleAudio.IsOn) psi.ArgumentList.Add("--no-audio");
            if (!ToggleProtoV2.IsOn) psi.ArgumentList.Add("--no-proto-v2");
            if (ToggleAutoAccept.IsOn) psi.ArgumentList.Add("--auto-accept");
            if (!TogglePin.IsOn) psi.ArgumentList.Add("--no-pin");
            if (CmbMonitor.SelectedItem is ComboBoxItem sel &&
                sel.Tag is string tag && int.TryParse(tag, out var monitorIndex))
            {
                psi.ArgumentList.Add("--monitor-index");
                psi.ArgumentList.Add(monitorIndex.ToString());
            }
            if (ToggleAllMonitors.IsOn) psi.ArgumentList.Add("--all-monitors");
            var (relaySrv, relayCode) = GetActiveRelay();
            if (relaySrv != null && relayCode != null)
            {
                psi.ArgumentList.Add("--relay"); psi.ArgumentList.Add(relaySrv);
                psi.ArgumentList.Add("--relay-code"); psi.ArgumentList.Add(relayCode);
            }
            var proc = Process.Start(psi)
                ?? throw new InvalidOperationException("Host-Prozess konnte nicht gestartet werden.");
            _hostProc = proc;
            _hostStdin = new StreamWriter(proc.StandardInput.BaseStream, new UTF8Encoding(false)) { AutoFlush = true };
            TxtHostLog.Text = "";
            ClearHostInfo();
            TxtHostStatus.Text = "Startet …";
            SetHostUiRunning(true);
            AppendLog($"[host] started pid={proc.Id}");
            _ = Task.Run(async () =>
            {
                try
                {
                    string? line;
                    while ((line = await proc.StandardOutput.ReadLineAsync().ConfigureAwait(false)) != null)
                        AppendHostLog(line);
                }
                catch { }
            });
            _ = Task.Run(async () =>
            {
                try
                {
                    string? line;
                    while ((line = await proc.StandardError.ReadLineAsync().ConfigureAwait(false)) != null)
                        AppendHostLog(line);
                }
                catch { }
            });
            _ = Task.Run(async () =>
            {
                try { await proc.WaitForExitAsync().ConfigureAwait(false); } catch { }
                DispatcherQueue.TryEnqueue(() =>
                {
                    if (ReferenceEquals(_hostProc, proc))
                    {
                        SetHostUiRunning(false);
                        ClearHostInfo();
                        TxtHostStatus.Text = "Beendet";
                    }
                });
            });
        }
        catch (Exception ex)
        {
            ShowError("Host-Start fehlgeschlagen", ex.Message);
        }
    }

    private void BtnStopHost_Click(object sender, RoutedEventArgs e)
    {
        StopHostProcess();
        SetHostUiRunning(false);
        ClearHostInfo();
        TxtHostStatus.Text = "Gestoppt";
    }

    private void ClearHostInfo()
    {
        TxtHostAddress.Text = "—";
        TxtHostPin.Text = "—";
        TxtHostInternet.Text = "—";
        TxtHostRelay.Text = "—";
        UpdateCopyButtons();
    }

    private void AppendHostLog(string line)
    {
        if (line.StartsWith("PARSRUST_APPROVAL_REQUEST:", StringComparison.Ordinal))
        {
            var peer = line["PARSRUST_APPROVAL_REQUEST:".Length..].Trim();
            DispatcherQueue.TryEnqueue(() =>
            {
                ApprovalBar.Message = $"Verbindungsanfrage von {peer} — annehmen?";
                ApprovalBar.IsOpen = true;
                TxtHostStatus.Text = $"Warte auf Bestätigung für {peer} …";
                SelectNav("host");
            });
            return;
        }
        AppendLog("[host] " + line);
        DispatcherQueue.TryEnqueue(() =>
        {
            TxtHostLog.Text += line + "\n";
            if (TxtHostLog.Text.Length > 20000)
                TxtHostLog.Text = TxtHostLog.Text[^10000..];
            ParseHostLine(line);
        });
    }

    private void ParseHostLine(string line)
    {
        var t = line.Trim();
        if (t.Contains("--host "))
        {
            var parts = t.Split(' ', StringSplitOptions.RemoveEmptyEntries);
            for (var i = 0; i + 1 < parts.Length; i++)
            {
                if (parts[i] == "--host") TxtHostAddress.Text = parts[i + 1];
                if (parts[i] == "--pin") TxtHostPin.Text = parts[i + 1];
            }
            TxtHostStatus.Text = "Aktiv";
        }
        else if (t.StartsWith("PIN") && t.Contains(':'))
        {
            TxtHostPin.Text = t[(t.IndexOf(':') + 1)..].Trim();
        }
        else if (t.StartsWith("Internet:") && t.Contains('('))
        {
            var rest = t["Internet:".Length..].Trim();
            TxtHostInternet.Text = rest.Split(' ')[0];
        }
        else if (t.StartsWith("Relay") && t.Contains(':'))
        {
            TxtHostRelay.Text = t[(t.IndexOf(':') + 1)..].Trim();
        }
        else if (t.Contains("Session aktiv"))
        {
            TxtHostStatus.Text = "Aktiv — Client verbunden";
        }
        else if (t.Contains("beendet") && t.Contains("Session"))
        {
            TxtHostStatus.Text = "Aktiv";
        }
        UpdateCopyButtons();
    }

    private static bool IsRealValue(string? text)
        => !string.IsNullOrWhiteSpace(text) && text != "—";

    private void UpdateCopyButtons()
    {
        BtnCopyAddress.IsEnabled = IsRealValue(TxtHostAddress.Text);
        BtnCopyPin.IsEnabled = IsRealValue(TxtHostPin.Text);
        BtnCopyInternet.IsEnabled = IsRealValue(TxtHostInternet.Text);
        BtnCopyRelay.IsEnabled = IsRealValue(TxtHostRelay.Text);
        BtnCopyAll.IsEnabled = IsRealValue(TxtHostPin.Text) || IsRealValue(TxtHostAddress.Text);
    }

    private void CopyText(string text, string status)
    {
        if (!IsRealValue(text)) return;
        var package = new DataPackage();
        package.SetText(text);
        Clipboard.SetContent(package);
        TxtHostStatus.Text = status;
    }

    private void BtnCopyAddress_Click(object sender, RoutedEventArgs e)
        => CopyText(TxtHostAddress.Text, "Adresse kopiert");

    private void BtnCopyPin_Click(object sender, RoutedEventArgs e)
        => CopyText(TxtHostPin.Text, "PIN kopiert");

    private void BtnCopyInternet_Click(object sender, RoutedEventArgs e)
        => CopyText(TxtHostInternet.Text, "Internet-Adresse kopiert");

    private void BtnCopyRelay_Click(object sender, RoutedEventArgs e)
        => CopyText(TxtHostRelay.Text, "Relay-Info kopiert");

    private void BtnCopyAll_Click(object sender, RoutedEventArgs e)
    {
        var lines = new List<string>();
        if (IsRealValue(TxtHostAddress.Text)) lines.Add($"Adresse: {TxtHostAddress.Text}");
        if (IsRealValue(TxtHostPin.Text)) lines.Add($"PIN: {TxtHostPin.Text}");
        if (IsRealValue(TxtHostInternet.Text)) lines.Add($"Internet: {TxtHostInternet.Text}");
        if (IsRealValue(TxtHostRelay.Text)) lines.Add($"Relay: {TxtHostRelay.Text}");
        var (relaySrv, relayCode) = GetActiveRelay();
        if (relaySrv != null && relayCode != null && IsRealValue(TxtHostPin.Text))
            lines.Add($"Client (Relay): parsrust client --relay {relaySrv} --relay-code {relayCode} --pin {TxtHostPin.Text}");
        else if (IsRealValue(TxtHostAddress.Text) && IsRealValue(TxtHostPin.Text))
            lines.Add($"Client: parsrust client --host {TxtHostAddress.Text} --pin {TxtHostPin.Text}");
        CopyText(string.Join("\n", lines), "Verbindungsdaten kopiert");
    }

    private void MainNav_SelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        var tag = (args.SelectedItem as NavigationViewItem)?.Tag as string;
        TabComputers.Visibility = tag == "pc" ? Visibility.Visible : Visibility.Collapsed;
        TabHost.Visibility = tag == "host" ? Visibility.Visible : Visibility.Collapsed;
        TabSettings.Visibility = tag == "settings" ? Visibility.Visible : Visibility.Collapsed;
    }

    private void SelectNav(string tag)
    {
        foreach (var item in MainNav.MenuItems)
        {
            if (item is NavigationViewItem nvi && nvi.Tag as string == tag)
            {
                MainNav.SelectedItem = nvi;
                break;
            }
        }
    }

    private void BtnBack_Click(object sender, RoutedEventArgs e) => SelectNav("pc");

    private void HostList_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (HostList.SelectedItem is DiscoveredHost h)
            InputHost.Text = h.Addr;
    }

    // Null-guards: ValueChanged fires while InitializeComponent still applies
    // the initial Value from XAML, before the label fields are assigned.
    private void FpsSlider_ValueChanged(object sender, Microsoft.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
    {
        if (TxtFpsValue != null) TxtFpsValue.Text = $"{(int)e.NewValue} FPS";
    }

    private void BitrateSlider_ValueChanged(object sender, Microsoft.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
    {
        if (TxtBitrateValue != null) TxtBitrateValue.Text = $"{(int)e.NewValue} Mbit/s";
    }

    private void ShowError(string title, string message)
    {
        ErrorBar.Title = title;
        ErrorBar.Message = message;
        ErrorBar.IsOpen = true;
    }

    private void BtnConnect_Click(object sender, RoutedEventArgs e)
    {
        var (relaySrv, relayCode) = GetActiveRelay();
        var host = InputHost.Text.Trim();
        if (ToggleRelay.IsOn && (relaySrv == null || relayCode == null))
        {
            ShowError("Relay unvollständig", "Bitte unter Einstellungen Relay-Server (IP:Port) und Relay-Code eintragen oder Relay deaktivieren.");
            return;
        }
        if (relaySrv == null && string.IsNullOrEmpty(host))
        {
            ShowError("Host fehlt", "Bitte Host/IP eingeben, einen Host aus der Liste wählen oder unter Einstellungen einen Relay-Server aktivieren.");
            return;
        }
        ErrorBar.IsOpen = false;
        _intentionalDisconnect = false;
        _reconnectAttempts = 0;
        _everConnected = false;
        _lastHost = host;
        _lastPin = InputPin.Password;
        _lastRelaySrv = relaySrv;
        _lastRelayCode = relayCode;
        StartSession();
    }

    private void StartSession()
    {
        try
        {
            _session?.Dispose();
            _session = new BackendSession();
            _session.FrameReceived += OnFrameReceived;
            _session.CursorReceived += OnCursorReceived;
            _session.MonitorsReceived += OnMonitorsReceived;
            _session.ClipboardReceived += OnClipboardReceived;
            _session.StatsReceived += OnStatsReceived;
            _session.FileReceived += OnFileReceived;
            _session.LogLine += line => AppendLog("[backend] " + line);
            _session.SessionEnded += reason =>
                DispatcherQueue.TryEnqueue(() => OnSessionEnded(reason));
            _session.StartClient(
                _lastHost ?? "",
                _lastPin ?? "",
                (int)FpsSlider.Value,
                (int)BitrateSlider.Value,
                ToggleAudio.IsOn,
                ToggleProtoV2.IsOn,
                _lastRelaySrv,
                _lastRelayCode,
                ToggleMic.IsOn);
        }
        catch (Exception ex)
        {
            ShowError("Verbinden fehlgeschlagen", ex.Message);
            return;
        }
        ShowViewer(_lastRelaySrv != null ? $"Relay {_lastRelaySrv} (Code {_lastRelayCode})" : _lastHost ?? "");
    }

    private void OnSessionEnded(string reason)
    {
        if (!_intentionalDisconnect && _everConnected && _reconnectAttempts < 5)
        {
            _reconnectAttempts++;
            var delayMs = Math.Min(3000 * _reconnectAttempts, 10000);
            AppendLog($"[ui] Verbindung getrennt ({reason}) — Reconnect {_reconnectAttempts}/5 in {delayMs / 1000}s");
            DisconnectUi($"Getrennt ({reason}) — neuer Versuch {_reconnectAttempts}/5 in {delayMs / 1000}s …");
            _ = ReconnectAfterDelayAsync(delayMs);
        }
        else
        {
            DisconnectUi(reason);
        }
    }

    private async Task ReconnectAfterDelayAsync(int delayMs)
    {
        try { await Task.Delay(delayMs); } catch { return; }
        if (_intentionalDisconnect) return;
        StartSession();
    }

    [DllImport("user32.dll")]
    private static extern int ShowCursor(bool bShow);

    private void SetLocalCursorHidden(bool hidden)
    {
        if (hidden == _localCursorHidden) return;
        _localCursorHidden = hidden;
        ShowCursor(!hidden);
    }

    private void ShowViewer(string host)
    {
        _inViewer = true;
        _sbsA = null;
        _sbsB = null;
        _frontIsB = false;
        _fw = _fh = 0;
        _lastNx = _lastNy = -1;
        _remoteCursorVisible = true;
        _hasCustomCursor = false;
        _cursorHotX = _cursorHotY = 0;
        RemoteCursorImage.Source = null;
        RemoteCursorImage.Visibility = Visibility.Collapsed;
        FallbackCursor.Visibility = Visibility.Collapsed;
        MainNav.Visibility = Visibility.Collapsed;
        ViewerGrid.Visibility = Visibility.Visible;
        TxtViewerStatus.Text = $"Verbinde mit {host} …";
        SetLocalCursorHidden(true);
        _clipTimer?.Start();
        _lastViewerFpsSent = (int)FpsSlider.Value;
        ViewerFpsSlider.Value = FpsSlider.Value;
        _lastViewerBitrateSent = (int)BitrateSlider.Value;
        ViewerBitrateSlider.Value = BitrateSlider.Value;
        VideoImage.Focus(FocusState.Programmatic);
    }

    private void DisconnectUi(string status)
    {
        _session?.Stop();
        _session?.Dispose();
        _session = null;
        _sbsA = null;
        _sbsB = null;
        _frontIsB = false;
        _cursorSbs = null;
        _hasCustomCursor = false;
        _cursorInsideViewer = false;
        RemoteCursorImage.Source = null;
        RemoteCursorImage.Visibility = Visibility.Collapsed;
        FallbackCursor.Visibility = Visibility.Collapsed;
        CmbViewerMonitor.Items.Clear();
        foreach (var entry in _recvFiles.Values)
        {
            try { entry.Stream.Dispose(); } catch { }
        }
        _recvFiles.Clear();
        ViewerStatsBorder.Visibility = Visibility.Collapsed;
        _lastStatsBytes = -1;
        _clipTimer?.Stop();
        SetLocalCursorHidden(false);
        VideoImage.Source = null;
        _inViewer = false;
        ViewerGrid.Visibility = Visibility.Collapsed;
        MainNav.Visibility = Visibility.Visible;
        TxtStatus.Text = status;
        SelectNav("pc");
        var isError = status.Contains("Fehler", StringComparison.OrdinalIgnoreCase) ||
                      status.Contains("falsch", StringComparison.OrdinalIgnoreCase) ||
                      status.Contains("abgelehnt", StringComparison.OrdinalIgnoreCase) ||
                      status.Contains("nicht erreichbar", StringComparison.OrdinalIgnoreCase);
        if (isError)
        {
            ShowError("Verbinden fehlgeschlagen", status);
            if (Application.Current.Resources["SystemFillColorCriticalBrush"] is Brush critical)
                TxtStatus.Foreground = critical;
        }
        else if (Application.Current.Resources["AccentTextFillColorPrimaryBrush"] is Brush accent)
        {
            TxtStatus.Foreground = accent;
        }
    }

    private void ViewerFpsSlider_ValueChanged(object sender, Microsoft.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
    {
        var v = (int)e.NewValue;
        TxtViewerFps.Text = $"FPS: {v}";
        if (v == _lastViewerFpsSent) return;
        _lastViewerFpsSent = v;
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"set_fps\",\"fps\":{v}}}"));
    }

    private void ViewerBitrateSlider_ValueChanged(object sender, Microsoft.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
    {
        var v = (int)e.NewValue;
        TxtViewerBitrate.Text = $"Bitrate: {v} Mbit/s";
        if (v == _lastViewerBitrateSent) return;
        _lastViewerBitrateSent = v;
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"set_bitrate\",\"bitrate_mbps\":{v}}}"));
    }

    private void BtnDisconnect_Click(object sender, RoutedEventArgs e)
    {
        _intentionalDisconnect = true;
        DisconnectUi("Getrennt.");
    }

    // Runs on the pipe reader thread; the actual bitmap upload happens on
    // the UI thread via the dispatcher.
    private static readonly object LogLock = new();
    private static bool _loggedFirstFrame;

    private static void AppendLog(string line)
    {
        try
        {
            lock (LogLock)
            {
                File.AppendAllText(
                    Path.Combine(AppContext.BaseDirectory, "parsrust-ui.log"),
                    $"{DateTime.Now:HH:mm:ss} {line}\n");
            }
        }
        catch { }
    }

    // Frame display is serialized through a one-slot mailbox: at most one
    // SetBitmapAsync is ever in flight (concurrent calls fail with
    // 0x800710DD), newer frames simply replace a still-waiting one.
    private readonly object _frameGate = new();
    private bool _frameInFlight;
    private (byte[] Rgba, int W, int H)? _pendingFrame;
    private int _frameErrorCount;

    private void OnFrameReceived(uint seq, int w, int h, byte[] rgba)
    {
        _everConnected = true;
        if (!_loggedFirstFrame)
        {
            _loggedFirstFrame = true;
            AppendLog($"first frame seq={seq} {w}x{h} bytes={rgba.Length}");
        }
        // SoftwareBitmapSource only accepts BGRA8: swap R/B here on the
        // reader thread (the array is exclusively ours at this point).
        for (var i = 0; i + 2 < rgba.Length; i += 4)
            (rgba[i], rgba[i + 2]) = (rgba[i + 2], rgba[i]);
        lock (_frameGate)
        {
            if (_frameInFlight)
            {
                _pendingFrame = (rgba, w, h);
                return;
            }
            _frameInFlight = true;
        }
        DispatcherQueue.TryEnqueue(() => _ = PumpFramesAsync(rgba, w, h));
    }

    private async Task PumpFramesAsync(byte[] rgba, int w, int h)
    {
        var current = (rgba, w, h);
        while (true)
        {
            await ShowFrameAsync(current.rgba, current.w, current.h);
            (byte[] Rgba, int W, int H)? next;
            lock (_frameGate)
            {
                next = _pendingFrame;
                _pendingFrame = null;
                if (next == null) _frameInFlight = false;
            }
            if (next == null) break;
            current = next.Value;
        }
    }

    private async Task ShowFrameAsync(byte[] rgba, int w, int h)
    {
        if (!_inViewer) return;
        SoftwareBitmap? bitmap = null;
        try
        {
            // In-memory DataWriter: WriteBytes copies synchronously into the
            // buffer; DetachBuffer yields it directly (FlushAsync on the
            // default in-memory writer fails with 0x800710DD).
            IBuffer detached;
            using (var writer = new DataWriter())
            {
                writer.WriteBytes(rgba);
                detached = writer.DetachBuffer();
            }
            bitmap = SoftwareBitmap.CreateCopyFromBuffer(detached, BitmapPixelFormat.Bgra8, w, h, BitmapAlphaMode.Ignore);
            // Double-buffered sources: fill the offscreen source, then swap
            // it in — SetBitmapAsync on the visible source flashes black.
            SoftwareBitmapSource target;
            if (_sbsA == null)
            {
                _sbsA = new SoftwareBitmapSource();
                target = _sbsA;
            }
            else if (_sbsB == null)
            {
                _sbsB = new SoftwareBitmapSource();
                target = _sbsB;
            }
            else
            {
                target = _frontIsB ? _sbsA : _sbsB;
            }
            await target.SetBitmapAsync(bitmap);
            VideoImage.Source = target;
            _frontIsB = ReferenceEquals(target, _sbsB);
            _fw = w;
            _fh = h;
            TxtViewerStatus.Text = $"{w}×{h}";
        }
        catch (Exception ex)
        {
            if (_frameErrorCount < 5)
            {
                _frameErrorCount++;
                AppendLog($"ShowFrameAsync failed ({w}x{h}): {ex}");
            }
        }
        finally
        {
            bitmap?.Dispose();
        }
    }

    private bool MapPointer(PointerRoutedEventArgs e, out float nx, out float ny)
    {
        nx = ny = 0;
        if (_fw == 0 || _fh == 0) return false;
        var pos = e.GetCurrentPoint(VideoImage).Position;
        double aw = VideoImage.ActualWidth, ah = VideoImage.ActualHeight;
        if (aw <= 0 || ah <= 0) return false;
        double scale = Math.Min(aw / _fw, ah / _fh);
        double rw = _fw * scale, rh = _fh * scale;
        double ox = (aw - rw) / 2.0, oy = (ah - rh) / 2.0;
        nx = (float)Math.Clamp((pos.X - ox) / rw, 0.0, 1.0);
        ny = (float)Math.Clamp((pos.Y - oy) / rh, 0.0, 1.0);
        return true;
    }

    private void SendMove(float nx, float ny, bool force)
    {
        if (!force && _lastNx >= 0 &&
            Math.Abs(nx - _lastNx) < 0.002f && Math.Abs(ny - _lastNy) < 0.002f) return;
        _lastNx = nx;
        _lastNy = ny;
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"mouse_move\",\"x\":{nx:0.####},\"y\":{ny:0.####}}}"));
    }

    private void UpdateCursorPosition()
    {
        if (!_inViewer || !_cursorInsideViewer || !_remoteCursorVisible)
        {
            RemoteCursorImage.Visibility = Visibility.Collapsed;
            FallbackCursor.Visibility = Visibility.Collapsed;
            return;
        }
        if (_hasCustomCursor && RemoteCursorImage.Source != null)
        {
            Canvas.SetLeft(RemoteCursorImage, _cursorX - _cursorHotX);
            Canvas.SetTop(RemoteCursorImage, _cursorY - _cursorHotY);
            RemoteCursorImage.Visibility = Visibility.Visible;
            FallbackCursor.Visibility = Visibility.Collapsed;
        }
        else
        {
            Canvas.SetLeft(FallbackCursor, _cursorX);
            Canvas.SetTop(FallbackCursor, _cursorY);
            FallbackCursor.Visibility = Visibility.Visible;
            RemoteCursorImage.Visibility = Visibility.Collapsed;
        }
    }

    private void ViewerGrid_PointerEntered(object sender, PointerRoutedEventArgs e)
    {
        _cursorInsideViewer = true;
        SetLocalCursorHidden(true);
        var pos = e.GetCurrentPoint(CursorOverlay).Position;
        _cursorX = pos.X;
        _cursorY = pos.Y;
        UpdateCursorPosition();
    }

    private void ViewerGrid_PointerExited(object sender, PointerRoutedEventArgs e)
    {
        _cursorInsideViewer = false;
        SetLocalCursorHidden(false);
        UpdateCursorPosition();
    }

    private void ViewerGrid_PointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (!_inViewer) return;
        _cursorInsideViewer = true;
        var pos = e.GetCurrentPoint(CursorOverlay).Position;
        _cursorX = pos.X;
        _cursorY = pos.Y;
        UpdateCursorPosition();
    }

    private static bool _loggedCursor;

    private void OnFileReceived(string json)
    {
        DispatcherQueue.TryEnqueue(() => ApplyFileMessage(json));
    }

    private void ApplyFileMessage(string json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            var kind = root.TryGetProperty("kind", out var k) ? k.GetString() ?? "" : "";
            var id = root.TryGetProperty("id", out var i) ? i.GetString() ?? "" : "";
            if (kind == "begin")
            {
                var name = root.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "";
                var safe = Path.GetFileName(name);
                if (string.IsNullOrEmpty(safe) || safe == "." || safe == "..") return;
                var dir = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
                    "Downloads", "ParsRust");
                Directory.CreateDirectory(dir);
                var stream = new FileStream(
                    Path.Combine(dir, safe), FileMode.Create, FileAccess.Write, FileShare.None);
                _recvFiles[id] = (stream, 0);
                AppendLog($"[ui] datei-empfang start: {safe}");
            }
            else if (kind == "chunk")
            {
                if (!_recvFiles.TryGetValue(id, out var entry)) return;
                var b64 = root.TryGetProperty("data_b64", out var d) ? d.GetString() ?? "" : "";
                var bytes = Convert.FromBase64String(b64);
                if (bytes.Length > 65536) return;
                entry.Stream.Write(bytes, 0, bytes.Length);
                _recvFiles[id] = (entry.Stream, entry.Received + bytes.Length);
            }
            else if (kind == "end")
            {
                if (_recvFiles.TryGetValue(id, out var entry))
                {
                    entry.Stream.Dispose();
                    _recvFiles.Remove(id);
                    AppendLog($"[ui] datei empfangen ({entry.Received} Byte)");
                }
            }
        }
        catch (Exception ex)
        {
            AppendLog($"[ui] datei-empfang fehler: {ex.Message}");
        }
    }

    private async void BtnSendFile_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            var picker = new Windows.Storage.Pickers.FileOpenPicker();
            picker.FileTypeFilter.Add("*");
            try
            {
                var hwnd = ((App)Application.Current).WindowHandle;
                if (hwnd != IntPtr.Zero)
                    WinRT.Interop.InitializeWithWindow.Initialize(picker, hwnd);
            }
            catch { }
            var file = await picker.PickSingleFileAsync();
            if (file == null) return;
            var bytes = await File.ReadAllBytesAsync(file.Path);
            var id = Guid.NewGuid().ToString("N")[..16];
            SendFileJson(new Dictionary<string, object>
            {
                ["kind"] = "file_begin", ["id"] = id, ["name"] = file.Name,
                ["size"] = bytes.Length, ["from_client"] = true,
            });
            const int chunkSize = 32 * 1024;
            for (var off = 0; off < bytes.Length; off += chunkSize)
            {
                var n = Math.Min(chunkSize, bytes.Length - off);
                SendFileJson(new Dictionary<string, object>
                {
                    ["kind"] = "file_chunk", ["id"] = id,
                    ["data_b64"] = Convert.ToBase64String(bytes, off, n),
                });
            }
            SendFileJson(new Dictionary<string, object>
            {
                ["kind"] = "file_end", ["id"] = id,
            });
            AppendLog($"[ui] datei gesendet: {file.Name} ({bytes.Length} Byte)");
        }
        catch (Exception ex)
        {
            AppendLog($"[ui] datei senden fehlgeschlagen: {ex.Message}");
        }
    }

    private void SendFileJson(Dictionary<string, object> obj)
        => _session?.SendInput(JsonSerializer.Serialize(obj));

    private void OnClipboardReceived(string text)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            _lastClipboardText = text;
            try
            {
                var package = new DataPackage();
                package.SetText(text);
                Clipboard.SetContent(package);
                AppendLog($"[ui] clipboard vom host uebernommen ({text.Length} Zeichen)");
            }
            catch (Exception ex)
            {
                AppendLog($"[ui] clipboard setzen fehlgeschlagen: {ex.Message}");
            }
        });
    }

    private async void ClipTimer_Tick(object? sender, object e)
    {
        if (_clipPollBusy || !_inViewer) return;
        _clipPollBusy = true;
        try
        {
            var content = Clipboard.GetContent();
            if (!content.Contains(StandardDataFormats.Text)) return;
            var text = await content.GetTextAsync();
            if (string.IsNullOrEmpty(text) || text.Length > 262144) return;
            if (text == _lastClipboardText) return;
            _lastClipboardText = text;
            var json = JsonSerializer.Serialize(new Dictionary<string, object>
            {
                ["kind"] = "clipboard",
                ["text"] = text,
            });
            _session?.SendInput(json);
            AppendLog("[ui] clipboard an host gesendet");
        }
        catch { }
        finally
        {
            _clipPollBusy = false;
        }
    }

    private static bool _loggedStats;

    private void OnStatsReceived(string json)
    {
        if (!_loggedStats)
        {
            _loggedStats = true;
            AppendLog($"[ui] stats received: {(json.Length > 90 ? json[..90] : json)}");
        }
        DispatcherQueue.TryEnqueue(() =>
        {
            try
            {
                using var doc = JsonDocument.Parse(json);
                var root = doc.RootElement;
                var fps = root.TryGetProperty("fps", out var f) ? f.GetDouble() : 0;
                var frames = root.TryGetProperty("frames_sent", out var fs) ? fs.GetInt64() : 0;
                var bytes = root.TryGetProperty("bytes_sent", out var b) ? b.GetInt64() : 0;
                var now = DateTime.UtcNow;
                var bitrate = "";
                if (_lastStatsBytes >= 0 && bytes >= _lastStatsBytes)
                {
                    var secs = (now - _lastStatsAt).TotalSeconds;
                    if (secs > 0.2)
                        bitrate = $" • {(bytes - _lastStatsBytes) * 8.0 / secs / 1_000_000.0:0.0} Mbit/s";
                }
                _lastStatsBytes = bytes;
                _lastStatsAt = now;
                TxtViewerStats.Text = $"{fps:0} FPS{bitrate} • {frames} Frames";
                ViewerStatsBorder.Visibility = Visibility.Visible;
            }
            catch (Exception ex)
            {
                AppendLog($"[ui] stats parse failed: {ex.Message}");
            }
        });
    }

    private void CmbScale_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        var tag = (CmbScale.SelectedItem as ComboBoxItem)?.Tag as string;
        VideoImage.Stretch = tag switch
        {
            "none" => Stretch.None,
            "fill" => Stretch.UniformToFill,
            _ => Stretch.Uniform,
        };
    }

    private void OnMonitorsReceived(string json)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            try
            {
                using var doc = JsonDocument.Parse(json);
                var root = doc.RootElement;
                var current = root.TryGetProperty("current", out var c) ? c.GetInt32() : 0;
                if (!root.TryGetProperty("monitors", out var monitors)) return;
                _applyingMonitors = true;
                try
                {
                    CmbViewerMonitor.Items.Clear();
                    var selected = -1;
                    var idx = 0;
                    foreach (var m in monitors.EnumerateArray())
                    {
                        var mi = m.TryGetProperty("index", out var i) ? i.GetInt32() : idx;
                        var name = m.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "";
                        var w = m.TryGetProperty("width", out var wp) ? wp.GetInt32() : 0;
                        var h = m.TryGetProperty("height", out var hp) ? hp.GetInt32() : 0;
                        var primary = m.TryGetProperty("primary", out var p) && p.GetBoolean();
                        CmbViewerMonitor.Items.Add(new ComboBoxItem
                        {
                            Content = $"Monitor {mi + 1}: {name} ({w}×{h})" + (primary ? " • primär" : ""),
                            Tag = mi.ToString(),
                        });
                        if (mi == current) selected = idx;
                        idx++;
                    }
                    if (selected >= 0) CmbViewerMonitor.SelectedIndex = selected;
                    else if (CmbViewerMonitor.Items.Count > 0) CmbViewerMonitor.SelectedIndex = 0;
                    AppendLog($"[ui] Monitore vom Host erhalten: {idx} (aktuell {current})");
                }
                finally
                {
                    _applyingMonitors = false;
                }
            }
            catch (Exception ex)
            {
                AppendLog($"[ui] Monitors-Parse fehlgeschlagen: {ex.Message}");
            }
        });
    }

    private void CmbViewerMonitor_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_applyingMonitors || !_inViewer) return;
        if (CmbViewerMonitor.SelectedItem is ComboBoxItem sel &&
            sel.Tag is string tag && int.TryParse(tag, out var idx))
        {
            _session?.SendInput(FormattableString.Invariant(
                $"{{\"kind\":\"set_monitor\",\"index\":{idx}}}"));
            AppendLog($"[ui] Monitorwechsel angefordert: Index {idx}");
        }
    }

    private void OnCursorReceived(bool visible, string shapeJson)
    {
        if (!_loggedCursor)
        {
            _loggedCursor = true;
            AppendLog($"cursor event visible={visible} shape={(shapeJson.Length > 80 ? shapeJson[..80] : shapeJson)}");
        }
        DispatcherQueue.TryEnqueue(() => _ = ApplyCursorAsync(visible, shapeJson));
    }

    private async Task ApplyCursorAsync(bool visible, string shapeJson)
    {
        _remoteCursorVisible = visible;
        if (!visible)
        {
            UpdateCursorPosition();
            return;
        }
        try
        {
            using var doc = JsonDocument.Parse(shapeJson);
            var root = doc.RootElement;
            var kind = root.TryGetProperty("kind", out var k) ? k.GetString() : "icon";
            if (kind == "custom")
            {
                var w = root.GetProperty("w").GetInt32();
                var h = root.GetProperty("h").GetInt32();
                var hx = root.TryGetProperty("hotspot_x", out var hxp) ? hxp.GetInt32() : 0;
                var hy = root.TryGetProperty("hotspot_y", out var hyp) ? hyp.GetInt32() : 0;
                var b64 = root.GetProperty("rgba_b64").GetString() ?? "";
                var rgba = Convert.FromBase64String(b64);
                if (w > 0 && h > 0 && rgba.Length == w * h * 4)
                {
                    // Convert straight RGBA8 -> premultiplied BGRA8 for SoftwareBitmapSource.
                    for (var i = 0; i + 3 < rgba.Length; i += 4)
                    {
                        var r = rgba[i];
                        var g = rgba[i + 1];
                        var b = rgba[i + 2];
                        var a = rgba[i + 3];
                        rgba[i] = (byte)((b * a + 127) / 255);
                        rgba[i + 1] = (byte)((g * a + 127) / 255);
                        rgba[i + 2] = (byte)((r * a + 127) / 255);
                        rgba[i + 3] = a;
                    }
                    IBuffer detached;
                    using (var writer = new DataWriter())
                    {
                        writer.WriteBytes(rgba);
                        detached = writer.DetachBuffer();
                    }
                    using var bmp = SoftwareBitmap.CreateCopyFromBuffer(
                        detached, BitmapPixelFormat.Bgra8, w, h, BitmapAlphaMode.Premultiplied);
                    var sbs = new SoftwareBitmapSource();
                    await sbs.SetBitmapAsync(bmp);
                    _cursorSbs = sbs;
                    RemoteCursorImage.Width = w;
                    RemoteCursorImage.Height = h;
                    RemoteCursorImage.Source = sbs;
                    _cursorHotX = hx;
                    _cursorHotY = hy;
                    _hasCustomCursor = true;
                }
            }
            else
            {
                _hasCustomCursor = false;
                _cursorHotX = 0;
                _cursorHotY = 0;
                RemoteCursorImage.Source = null;
            }
        }
        catch
        {
            _hasCustomCursor = false;
        }
        UpdateCursorPosition();
    }

    private void VideoImage_PointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (!_inViewer || !MapPointer(e, out var nx, out var ny)) return;
        SendMove(nx, ny, false);
    }

    private void VideoImage_PointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (!_inViewer) return;
        VideoImage.CapturePointer(e.Pointer);
        if (!MapPointer(e, out var nx, out var ny)) return;
        SendMove(nx, ny, true);
        var props = e.GetCurrentPoint(VideoImage).Properties;
        var btn = props.IsLeftButtonPressed ? "left"
                : props.IsRightButtonPressed ? "right" : "middle";
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"mouse_button\",\"button\":\"{btn}\",\"pressed\":true,\"x\":{nx:0.####},\"y\":{ny:0.####}}}"));
    }

    private void VideoImage_PointerReleased(object sender, PointerRoutedEventArgs e)
    {
        if (!_inViewer) return;
        if (!MapPointer(e, out var nx, out var ny)) return;
        var props = e.GetCurrentPoint(VideoImage).Properties;
        // On release the pressed flags are already cleared; use the pointer
        // type-independent fallback: left button for the primary release.
        _ = props;
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"mouse_button\",\"button\":\"left\",\"pressed\":false,\"x\":{nx:0.####},\"y\":{ny:0.####}}}"));
    }

    private void VideoImage_PointerWheelChanged(object sender, PointerRoutedEventArgs e)
    {
        if (!_inViewer) return;
        var delta = e.GetCurrentPoint(VideoImage).Properties.MouseWheelDelta;
        var dy = delta / 120f;
        _session?.SendInput(FormattableString.Invariant(
            $"{{\"kind\":\"mouse_wheel\",\"dx\":0.0,\"dy\":{dy:0.0}}}"));
    }

    private static string? VkToRemoteKey(VirtualKey key)
    {
        var vk = (int)key;
        return vk switch
        {
            0x0D => "enter",
            0x1B => "escape",
            0x08 => "backspace",
            0x2E => "delete",
            0x2D => "insert",
            0x24 => "home",
            0x23 => "end",
            0x21 => "page_up",
            0x22 => "page_down",
            0x26 => "arrow_up",
            0x28 => "arrow_down",
            0x25 => "arrow_left",
            0x27 => "arrow_right",
            0x11 or 0xA2 => "control_left",
            0xA3 => "control_right",
            0x10 or 0xA0 => "shift_left",
            0xA1 => "shift_right",
            0x12 or 0xA4 => "alt_left",
            0xA5 => "alt_right",
            0x5B => "meta_left",
            0x5C => "meta_right",
            0x20 => "space",
            0x09 => "tab",
            0x14 => "caps_lock",
            0xBD => "minus",
            0xBB => "equal",
            0xDB => "bracket_left",
            0xDD => "bracket_right",
            0xBA => "semicolon",
            0xDE => "quote",
            0xDC => "backslash",
            0xBC => "comma",
            0xBE => "period",
            0xBF => "slash",
            0xC0 => "backquote",
            _ when vk >= 0x41 && vk <= 0x5A => ((char)(vk - 0x41 + 'a')).ToString(),
            _ when vk >= '0' && vk <= '9' => $"num{vk - '0'}",
            _ when vk >= 0x70 && vk <= 0x7B => $"f{vk - 0x6F}",
            _ => null,
        };
    }

    private void MainPage_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (!_inViewer) return;
        var key = VkToRemoteKey(e.Key);
        if (key != null)
            _session?.SendInput($"{{\"kind\":\"key\",\"key\":\"{key}\",\"pressed\":true}}");
    }

    private void MainPage_KeyUp(object sender, KeyRoutedEventArgs e)
    {
        if (!_inViewer) return;
        var key = VkToRemoteKey(e.Key);
        if (key != null)
            _session?.SendInput($"{{\"kind\":\"key\",\"key\":\"{key}\",\"pressed\":false}}");
    }
}
