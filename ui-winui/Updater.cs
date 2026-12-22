using System.Net.Http;
using System.Reflection;
using System.Text;
using System.Text.Json;

namespace ParsRustUI;

/// <summary>
/// GitHub-Releases auto-updater: compares the latest release tag with
/// the running assembly version, downloads the MSI asset and (unless
/// dry-run) hands it to msiexec for a per-machine upgrade. Works
/// unauthenticated for public repos; for private repos a token can be
/// supplied via PARSRUST_GITHUB_TOKEN or
/// %APPDATA%\ParsRust\github-token.txt.
/// </summary>
public static class Updater
{
    private const string Repo = "Malionaro/parsrust";

    public sealed record UpdateInfo(string Version, string DownloadUrl, long Size, string AssetName);

    public static bool IsDryRun =>
        Environment.GetEnvironmentVariable("PARSRUST_UPDATER_DRYRUN") == "1";

    public static Version CurrentVersion()
    {
        var overrideVersion = Environment.GetEnvironmentVariable("PARSRUST_UPDATER_CURRENT_VERSION");
        if (!string.IsNullOrWhiteSpace(overrideVersion) &&
            Version.TryParse(overrideVersion.Trim().TrimStart('v', 'V'), out var parsed))
        {
            return Normalize(parsed);
        }
        return Normalize(Assembly.GetExecutingAssembly().GetName().Version ?? new Version(0, 0, 0));
    }

    private static Version Normalize(Version v) => new(v.Major, v.Minor, Math.Max(v.Build, 0));

    private static HttpClient CreateClient()
    {
        var client = new HttpClient { Timeout = TimeSpan.FromSeconds(30) };
        client.DefaultRequestHeaders.UserAgent.ParseAdd("ParsRustUpdater");
        client.DefaultRequestHeaders.Accept.ParseAdd("application/vnd.github+json");
        var token = Environment.GetEnvironmentVariable("PARSRUST_GITHUB_TOKEN");
        if (string.IsNullOrWhiteSpace(token))
        {
            try
            {
                var file = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                    "ParsRust", "github-token.txt");
                if (File.Exists(file)) token = File.ReadAllText(file).Trim();
            }
            catch { }
        }
        if (!string.IsNullOrWhiteSpace(token))
        {
            client.DefaultRequestHeaders.Authorization =
                new System.Net.Http.Headers.AuthenticationHeaderValue("Bearer", token.Trim());
        }
        return client;
    }

    /// Returns update info when the latest GitHub release is newer than
    /// the running version, else null.
    public static async Task<UpdateInfo?> CheckAsync(CancellationToken ct = default)
    {
        using var client = CreateClient();
        var json = await client.GetStringAsync(
            $"https://api.github.com/repos/{Repo}/releases/latest", ct);
        using var doc = JsonDocument.Parse(json);
        var root = doc.RootElement;
        if (!root.TryGetProperty("tag_name", out var tagEl)) return null;
        var tag = tagEl.GetString()?.Trim().TrimStart('v', 'V') ?? "";
        if (!Version.TryParse(tag, out var latest)) return null;
        latest = Normalize(latest);
        if (latest <= CurrentVersion()) return null;

        string? url = null;
        var size = 0L;
        var name = "";
        if (root.TryGetProperty("assets", out var assets))
        {
            foreach (var asset in assets.EnumerateArray())
            {
                var assetName = asset.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "";
                if (!assetName.EndsWith(".msi", StringComparison.OrdinalIgnoreCase)) continue;
                name = assetName;
                url = asset.TryGetProperty("browser_download_url", out var u) ? u.GetString() : null;
                size = asset.TryGetProperty("size", out var s) ? s.GetInt64() : 0;
                break;
            }
        }
        return url == null ? null : new UpdateInfo(latest.ToString(), url, size, name);
    }

    /// Downloads the update MSI to %TEMP%\ParsRust\ and returns its path.
    public static async Task<string> DownloadAsync(
        UpdateInfo info, IProgress<int>? progress, CancellationToken ct = default)
    {
        var dir = Path.Combine(Path.GetTempPath(), "ParsRust");
        Directory.CreateDirectory(dir);
        var dest = Path.Combine(dir,
            string.IsNullOrWhiteSpace(info.AssetName)
                ? $"ParsRust-Setup-{info.Version}-x64.msi"
                : info.AssetName);
        using var client = CreateClient();
        using var resp = await client.GetAsync(
            info.DownloadUrl, HttpCompletionOption.ResponseHeadersRead, ct);
        resp.EnsureSuccessStatusCode();
        var total = resp.Content.Headers.ContentLength ?? (info.Size > 0 ? info.Size : null);
        await using var src = await resp.Content.ReadAsStreamAsync(ct);
        await using var dst = new FileStream(dest, FileMode.Create, FileAccess.Write, FileShare.None);
        var buffer = new byte[81920];
        long done = 0;
        int read;
        while ((read = await src.ReadAsync(buffer, ct)) > 0)
        {
            await dst.WriteAsync(buffer.AsMemory(0, read), ct);
            done += read;
            if (total is > 0) progress?.Report((int)(done * 100 / total.Value));
        }
        return dest;
    }
}
