// ParsRust native C UI (Win32): Parsec-like launcher (Computers +
// Einstellungen, Windows-11-Settings style) in front, video view behind
// "Verbinden". All streaming stays in the Rust backend: this program
// starts ParsRust.exe (client --frame-pipe ... --input-stdin), renders
// decoded frames arriving on a named pipe via GDI StretchDIBits and
// sends mouse/keyboard input back as JSON lines on the backend's stdin.
// Build: scripts/build-c-ui.ps1 (MSVC cl, /SUBSYSTEM:WINDOWS).

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <commctrl.h>
#include <uxtheme.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

#ifndef TB_ENDSCROLL
#define TB_ENDSCROLL 8
#endif

#define C_BG        RGB(32, 32, 32)
#define C_PANEL     RGB(43, 43, 43)
#define C_CARD      RGB(43, 43, 43)
#define C_BORDER    RGB(59, 59, 59)
#define C_NAVSEL    RGB(45, 45, 45)
#define C_NAVHOVER  RGB(38, 38, 38)
#define C_EDIT      RGB(43, 43, 43)
#define C_ACCENT    RGB(76, 194, 255)
#define C_BTN       RGB(0, 95, 184)
#define C_BTNDARK   RGB(0, 71, 140)
#define C_TEXT      RGB(255, 255, 255)
#define C_MUTED     RGB(163, 163, 163)
#define C_SW_OFF    RGB(58, 58, 58)
#define C_KNOB_OFF  RGB(163, 163, 163)

#define ID_NAV_PC        600
#define ID_NAV_SETTINGS  601
#define ID_LISTBOX       610
#define ID_HOST_EDIT     620
#define ID_PIN_EDIT      621
#define ID_CONNECT       622
#define ID_STATUS        630
#define ID_FPS_TRACK     640
#define ID_FPS_LABEL     641
#define ID_BR_TRACK      642
#define ID_BR_LABEL      643
#define ID_CHK_AUDIO     650
#define ID_CHK_NATIVE    651
#define ID_CHK_V2        652
#define ID_BACK_BTN      660
#define ID_DISCONNECT    670
#define ID_CARD_LIST     800
#define ID_CARD_VIDEO    801
#define ID_CARD_OPTIONS  802

#define WM_APP_DISCOVERED (WM_APP + 1)
#define WM_APP_PIPE_DONE  (WM_APP + 2)
#define TIMER_ANIM 1
#define SUBCLASS_NAV_BASE 100

typedef struct {
    wchar_t instance[160];
    wchar_t addr[96];
} HostEntry;

static HWND g_hwnd;
static HWND hBrandTitle, hBrandSub, hNavPc, hNavSettings;
static HWND hTitlePc, hSubtitlePc, hCardList, hListbox;
static HWND hHostLabel, hHostEdit, hPinLabel, hPinEdit, hConnectBtn, hStatusLabel;
static HWND hTitleSettings, hCardVideo, hCardOptions;
static HWND hFpsCaption, hFpsTrack, hFpsLabel, hBrCaption, hBrTrack, hBrLabel;
static HWND hChkAudio, hChkNative, hChkV2, hBackBtn, hDisconnectBtn;

static HFONT g_fontTitle, g_fontBrand, g_fontBody, g_fontIcon;
static HBRUSH g_brushBg, g_brushPanel, g_brushEdit, g_brushBlack;

static int g_tab = 0;            // 0 computers, 1 settings
static int g_animDx = 0;         // slide-in offset 28 -> 0
static UINT g_hoverNav = 0;
static float g_knobPos[3] = {1.0f, 1.0f, 1.0f};
static float g_knobTarget[3] = {1.0f, 1.0f, 1.0f};

static HostEntry g_hosts[32];
static int g_hostCount = 0;
static wchar_t g_backend[MAX_PATH] = {0};

// Video session state
static int g_videoMode = 0;
static volatile LONG g_readerStop = 0;
static HANDLE g_backendProc = NULL;
static HANDLE g_backendStdin = NULL;
static HANDLE g_pipeHandle = INVALID_HANDLE_VALUE;
static CRITICAL_SECTION g_frameCS;
static unsigned char *g_frameBits = NULL;
static int g_frameW = 0, g_frameH = 0;
static unsigned g_frameSeq = 0;
static RECT g_videoRect = {0, 0, 0, 0};
static float g_lastNx = -1.0f, g_lastNy = -1.0f;

static HWND CreateCtrl(const wchar_t *cls, const wchar_t *text, DWORD style,
                       int x, int y, int w, int ht, int id) {
    HWND ctrl = CreateWindowExW(0, cls, text, WS_CHILD | WS_VISIBLE | style, x, y, w, ht,
                                g_hwnd, (HMENU)(INT_PTR)id, NULL, NULL);
    if (ctrl) SetWindowTheme(ctrl, L"Explorer", NULL);
    return ctrl;
}

static void SetCtlFont(HWND h, HFONT f) {
    if (h && f) SendMessageW(h, WM_SETFONT, (WPARAM)f, TRUE);
}

static void ResolveBackendPath(void) {
    wchar_t buf[MAX_PATH];
    DWORD n = GetEnvironmentVariableW(L"PARSRUST_BACKEND", buf, MAX_PATH);
    if (n > 0 && n < MAX_PATH) { wcscpy_s(g_backend, MAX_PATH, buf); return; }
    wchar_t exeDir[MAX_PATH];
    DWORD len = GetModuleFileNameW(NULL, exeDir, MAX_PATH);
    if (len > 0) {
        wchar_t *slash = wcsrchr(exeDir, L'\\');
        if (slash) *slash = 0;
        const wchar_t *names[2] = {L"\\ParsRust.exe", L"\\parsrust.exe"};
        for (int i = 0; i < 2; i++) {
            wchar_t cand[MAX_PATH];
            wsprintfW(cand, L"%s%s", exeDir, names[i]);
            if (GetFileAttributesW(cand) != INVALID_FILE_ATTRIBUTES) {
                wcscpy_s(g_backend, MAX_PATH, cand);
                return;
            }
        }
    }
    if (GetFileAttributesW(L"E:\\VS\\Parsrust\\ParsRust.exe") != INVALID_FILE_ATTRIBUTES) {
        wcscpy_s(g_backend, MAX_PATH, L"E:\\VS\\Parsrust\\ParsRust.exe");
        return;
    }
    wcscpy_s(g_backend, MAX_PATH, L"ParsRust.exe");
}

// ---------------- drawing helpers ----------------

static void DrawPill(HDC hdc, const RECT *rc, int pressed, const wchar_t *text, int accent) {
    HBRUSH bg = CreateSolidBrush(C_BG);
    RECT full = *rc;
    FillRect(hdc, &full, bg);
    DeleteObject(bg);
    COLORREF color = accent ? (pressed ? C_BTNDARK : C_BTN) : C_PANEL;
    HBRUSH brush = CreateSolidBrush(color);
    HPEN pen = CreatePen(PS_SOLID, 1, color);
    HGDIOBJ ob = SelectObject(hdc, brush);
    HGDIOBJ op = SelectObject(hdc, pen);
    RoundRect(hdc, rc->left, rc->top, rc->right, rc->bottom, 12, 12);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(brush);
    DeleteObject(pen);
    SetTextColor(hdc, accent ? RGB(255,255,255) : C_TEXT);
    SetBkColor(hdc, color);
    RECT tr = *rc;
    DrawTextW(hdc, text, -1, &tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

static void DrawCard(HDC hdc, const RECT *rc) {
    HBRUSH bg = CreateSolidBrush(C_BG);
    RECT full = *rc;
    FillRect(hdc, &full, bg);
    DeleteObject(bg);
    HBRUSH brush = CreateSolidBrush(C_CARD);
    HPEN pen = CreatePen(PS_SOLID, 1, C_BORDER);
    HGDIOBJ ob = SelectObject(hdc, brush);
    HGDIOBJ op = SelectObject(hdc, pen);
    RoundRect(hdc, rc->left, rc->top, rc->right, rc->bottom, 16, 16);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(brush);
    DeleteObject(pen);
}

static void DrawNavItem(HDC hdc, const RECT *rc, int active, int hovered,
                        const wchar_t *glyph, const wchar_t *label) {
    HBRUSH bg = CreateSolidBrush(C_BG);
    RECT full = *rc;
    FillRect(hdc, &full, bg);
    DeleteObject(bg);
    if (active || hovered) {
        COLORREF c = active ? C_NAVSEL : C_NAVHOVER;
        HBRUSH brush = CreateSolidBrush(c);
        HPEN pen = CreatePen(PS_SOLID, 1, c);
        HGDIOBJ ob = SelectObject(hdc, brush);
        HGDIOBJ op = SelectObject(hdc, pen);
        RoundRect(hdc, rc->left, rc->top, rc->right, rc->bottom, 10, 10);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        DeleteObject(brush);
        DeleteObject(pen);
        SetBkColor(hdc, c);
    } else {
        SetBkColor(hdc, C_BG);
    }
    HGDIOBJ oldFont = SelectObject(hdc, g_fontIcon);
    SetTextColor(hdc, active ? C_ACCENT : C_MUTED);
    RECT ir = {rc->left + 10, rc->top, rc->left + 36, rc->bottom};
    DrawTextW(hdc, glyph, -1, &ir, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, oldFont);
    SetTextColor(hdc, active ? C_TEXT : C_MUTED);
    RECT tr = {rc->left + 40, rc->top, rc->right - 8, rc->bottom};
    DrawTextW(hdc, label, -1, &tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
}

static void DrawSwitch(HDC hdc, const RECT *rc, const wchar_t *label, float anim01) {
    HBRUSH bg = CreateSolidBrush(C_CARD);
    RECT full = *rc;
    FillRect(hdc, &full, bg);
    DeleteObject(bg);
    SetTextColor(hdc, C_TEXT);
    SetBkColor(hdc, C_CARD);
    RECT tr = {rc->left + 4, rc->top, rc->right - 64, rc->bottom};
    DrawTextW(hdc, label, -1, &tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    const int sw = 40, sh = 20;
    int sx = rc->right - sw - 4;
    int sy = rc->top + ((rc->bottom - rc->top) - sh) / 2;
    int on = anim01 > 0.5f;
    COLORREF trackC = on ? C_BTN : C_SW_OFF;
    COLORREF knobC = on ? RGB(255,255,255) : C_KNOB_OFF;
    HBRUSH brush = CreateSolidBrush(trackC);
    HPEN pen = CreatePen(PS_SOLID, 1, on ? trackC : C_MUTED);
    HGDIOBJ ob = SelectObject(hdc, brush);
    HGDIOBJ op = SelectObject(hdc, pen);
    RoundRect(hdc, sx, sy, sx + sw, sy + sh, sh, sh);
    const int kd = 14;
    int cx = sx + 10 + (int)((sw - 20) * anim01);
    HBRUSH knobBrush = CreateSolidBrush(knobC);
    HGDIOBJ okb = SelectObject(hdc, knobBrush);
    int ky = sy + (sh - kd) / 2;
    Ellipse(hdc, cx - kd / 2, ky, cx - kd / 2 + kd, ky + kd);
    SelectObject(hdc, okb);
    DeleteObject(knobBrush);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(brush);
    DeleteObject(pen);
}

// ---------------- layout ----------------

static void Pos(HWND hwnd, int x, int y, int w, int ht) {
    if (hwnd) SetWindowPos(hwnd, NULL, x, y, w, ht, SWP_NOZORDER);
}

static void LayoutAll(void) {
    RECT rc;
    GetClientRect(g_hwnd, &rc);
    int cw = rc.right - rc.left;
    int nav_w = cw >= 720 ? 268 : 196;
    Pos(hBrandTitle, 20, 20, nav_w - 32, 34);
    Pos(hBrandSub, 20, 58, nav_w - 32, 20);
    Pos(hNavPc, 12, 104, nav_w - 24, 42);
    Pos(hNavSettings, 12, 154, nav_w - 24, 42);
    int x0 = nav_w + 28 + g_animDx;
    int content_w = cw - (nav_w + 28) - 28;
    if (content_w < 220) content_w = 220;
    // Computers page
    Pos(hTitlePc, x0, 28, content_w, 40);
    Pos(hSubtitlePc, x0, 74, content_w, 22);
    Pos(hCardList, x0, 112, content_w, 196);
    Pos(hListbox, x0 + 12, 124, content_w - 24, 172);
    Pos(hHostLabel, x0, 324, content_w, 18);
    Pos(hHostEdit, x0, 346, content_w < 520 ? content_w : 520, 30);
    Pos(hPinLabel, x0, 392, content_w, 18);
    Pos(hPinEdit, x0, 414, 260, 30);
    Pos(hConnectBtn, x0, 462, 190, 38);
    Pos(hStatusLabel, x0, 516, content_w, 22);
    // Settings page
    Pos(hTitleSettings, x0, 28, content_w, 40);
    Pos(hCardVideo, x0, 88, content_w, 168);
    Pos(hFpsCaption, x0 + 20, 106, content_w - 40, 20);
    Pos(hFpsTrack, x0 + 20, 128, content_w - 220 > 180 ? content_w - 220 : 180, 26);
    Pos(hFpsLabel, x0 + content_w - 180, 130, 160, 22);
    Pos(hBrCaption, x0 + 20, 172, content_w - 40, 20);
    Pos(hBrTrack, x0 + 20, 194, content_w - 220 > 180 ? content_w - 220 : 180, 26);
    Pos(hBrLabel, x0 + content_w - 180, 196, 160, 22);
    Pos(hCardOptions, x0, 272, content_w, 132);
    Pos(hChkAudio, x0 + 20, 290, content_w - 40, 30);
    Pos(hChkNative, x0 + 20, 326, content_w - 40, 30);
    Pos(hChkV2, x0 + 20, 362, content_w - 40, 30);
    Pos(hBackBtn, x0, 424, 160, 36);
    // Video mode
    Pos(hDisconnectBtn, 12, 12, 150, 36);
}

static void Show(HWND h, int cmd) { if (h) ShowWindow(h, cmd); }

static void ShowTab(int tab) {
    g_tab = tab;
    int pc = tab == 0 ? SW_SHOW : SW_HIDE;
    int st = tab == 0 ? SW_HIDE : SW_SHOW;
    HWND pcList[] = {hTitlePc, hSubtitlePc, hCardList, hListbox, hHostLabel,
                     hHostEdit, hPinLabel, hPinEdit, hConnectBtn, hStatusLabel};
    for (size_t i = 0; i < sizeof(pcList)/sizeof(pcList[0]); i++) Show(pcList[i], pc);
    HWND stList[] = {hTitleSettings, hCardVideo, hCardOptions, hFpsCaption, hFpsTrack,
                     hFpsLabel, hBrCaption, hBrTrack, hBrLabel, hChkAudio, hChkNative,
                     hChkV2, hBackBtn};
    for (size_t i = 0; i < sizeof(stList)/sizeof(stList[0]); i++) Show(stList[i], st);
    InvalidateRect(hNavPc, NULL, TRUE);
    InvalidateRect(hNavSettings, NULL, TRUE);
    g_animDx = 28;
    SetTimer(g_hwnd, TIMER_ANIM, 16, NULL);
    LayoutAll();
}

// ---------------- nav hover subclass ----------------

static LRESULT CALLBACK NavButtonProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp,
                                      UINT_PTR subclassId, DWORD_PTR refData) {
    (void)subclassId;
    UINT myId = (UINT)refData;
    if (msg == WM_MOUSEMOVE) {
        if (g_hoverNav != myId) {
            g_hoverNav = myId;
            InvalidateRect(hwnd, NULL, FALSE);
        }
        TRACKMOUSEEVENT tme;
        memset(&tme, 0, sizeof(tme));
        tme.cbSize = sizeof(tme);
        tme.dwFlags = TME_LEAVE;
        tme.hwndTrack = hwnd;
        TrackMouseEvent(&tme);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if (msg == WM_MOUSELEAVE) {
        if (g_hoverNav == myId) g_hoverNav = 0;
        InvalidateRect(hwnd, NULL, FALSE);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    return DefSubclassProc(hwnd, msg, wp, lp);
}

// ---------------- discovery thread ----------------

static int ReadExact(HANDLE h, void *buf, DWORD n) {
    DWORD got = 0;
    while (got < n) {
        DWORD r = 0;
        if (!ReadFile(h, (unsigned char *)buf + got, n - got, &r, NULL) || r == 0) return 0;
        got += r;
    }
    return 1;
}

static DWORD WINAPI DiscoveryThread(LPVOID param) {
    HWND hwnd = (HWND)param;
    HANDLE outRead = NULL, outWrite = NULL;
    SECURITY_ATTRIBUTES sa;
    memset(&sa, 0, sizeof(sa));
    sa.nLength = sizeof(sa);
    sa.bInheritHandle = TRUE;
    if (!CreatePipe(&outRead, &outWrite, &sa, 0)) return 0;
    SetHandleInformation(outRead, HANDLE_FLAG_INHERIT, 0);
    STARTUPINFOW si;
    memset(&si, 0, sizeof(si));
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = outWrite;
    si.hStdError = outWrite;
    si.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
    wchar_t cmd[1024];
    wsprintfW(cmd, L"\"%s\" discover-json --timeout-ms 4000", g_backend);
    PROCESS_INFORMATION pi;
    memset(&pi, 0, sizeof(pi));
    if (!CreateProcessW(NULL, cmd, NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi)) {
        CloseHandle(outRead);
        CloseHandle(outWrite);
        return 0;
    }
    CloseHandle(outWrite);
    // Read all stdout (small JSON array), as UTF-8 bytes.
    char *data = (char *)malloc(65536);
    DWORD total = 0;
    if (data) {
        DWORD r;
        while (ReadFile(outRead, data + total, 65536 - 1 - total, &r, NULL) && r > 0) {
            total += r;
            if (total >= 65536 - 1) break;
        }
        data[total] = 0;
    }
    WaitForSingleObject(pi.hProcess, 6000);
    CloseHandle(pi.hProcess);
    CloseHandle(pi.hThread);
    CloseHandle(outRead);
    // Parse JSON strings in order: "instance", <v>, "addr", <v>, ...
    g_hostCount = 0;
    if (data) {
        wchar_t wbuf[65536];
        int wn = MultiByteToWideChar(CP_UTF8, 0, data, -1, wbuf, 65536);
        free(data);
        if (wn > 0) {
            wchar_t tokens[128][192];
            int ntok = 0;
            const wchar_t *p = wbuf;
            while (*p && ntok < 128) {
                if (*p == L'"') {
                    p++;
                    int ti = 0;
                    while (*p && *p != L'"' && ti < 190) {
                        if (*p == L'\\' && p[1]) p++;
                        tokens[ntok][ti++] = *p++;
                    }
                    tokens[ntok][ti] = 0;
                    ntok++;
                    if (*p == L'"') p++;
                } else {
                    p++;
                }
            }
            // serde_json without preserve_order sorts keys ("addr" before
            // "instance"), so collect both fields before emitting an entry.
            wchar_t pendingInst[160] = {0};
            wchar_t pendingAddr[96] = {0};
            for (int i = 0; i + 1 < ntok && g_hostCount < 32; i++) {
                if (wcscmp(tokens[i], L"instance") == 0) {
                    wcscpy_s(pendingInst, 160, tokens[i + 1]);
                } else if (wcscmp(tokens[i], L"addr") == 0) {
                    wcscpy_s(pendingAddr, 96, tokens[i + 1]);
                }
                if (pendingInst[0] && pendingAddr[0]) {
                    wcscpy_s(g_hosts[g_hostCount].instance, 160, pendingInst);
                    wcscpy_s(g_hosts[g_hostCount].addr, 96, pendingAddr);
                    g_hostCount++;
                    pendingInst[0] = 0;
                    pendingAddr[0] = 0;
                }
            }
        }
    }
    PostMessageW(hwnd, WM_APP_DISCOVERED, 0, 0);
    return 0;
}

// ---------------- backend session ----------------

static void SendJsonLine(const char *line) {
    if (!g_backendStdin || g_backendStdin == INVALID_HANDLE_VALUE) return;
    DWORD written = 0;
    char buf[512];
    size_t len = strlen(line);
    if (len > sizeof(buf) - 2) len = sizeof(buf) - 2;
    memcpy(buf, line, len);
    buf[len++] = '\n';
    buf[len] = 0;
    // Input helpers are only called from the UI thread.
    WriteFile(g_backendStdin, buf, (DWORD)len, &written, NULL);
}

static DWORD WINAPI PipeReaderThread(LPVOID param) {
    (void)param;
    wchar_t pipePath[128];
    wsprintfW(pipePath, L"\\\\.\\pipe\\parsrust-ui-%lu", GetCurrentProcessId());
    HANDLE h = INVALID_HANDLE_VALUE;
    for (int i = 0; i < 200 && !g_readerStop; i++) {
        h = CreateFileW(pipePath, GENERIC_READ, 0, NULL, OPEN_EXISTING, 0, NULL);
        if (h != INVALID_HANDLE_VALUE) break;
        Sleep(50);
    }
    if (h == INVALID_HANDLE_VALUE) {
        if (!g_readerStop) PostMessageW(g_hwnd, WM_APP_PIPE_DONE, 0, 0);
        return 0;
    }
    g_pipeHandle = h;
    while (!g_readerStop) {
        unsigned char header[12];
        if (!ReadExact(h, header, 12)) break;
        unsigned seq, len;
        unsigned short w, hh;
        memcpy(&seq, header, 4);
        memcpy(&w, header + 4, 2);
        memcpy(&hh, header + 6, 2);
        memcpy(&len, header + 8, 4);
        if (len != (unsigned)w * (unsigned)hh * 4u) break;
        unsigned char *buf = (unsigned char *)malloc(len ? len : 1);
        if (!buf) break;
        if (!ReadExact(h, buf, len)) { free(buf); break; }
        EnterCriticalSection(&g_frameCS);
        free(g_frameBits);
        g_frameBits = buf;
        g_frameW = w;
        g_frameH = hh;
        g_frameSeq = seq;
        LeaveCriticalSection(&g_frameCS);
        InvalidateRect(g_hwnd, NULL, FALSE);
    }
    CloseHandle(h);
    g_pipeHandle = INVALID_HANDLE_VALUE;
    if (!g_readerStop) PostMessageW(g_hwnd, WM_APP_PIPE_DONE, 0, 0);
    return 0;
}

static void SetLauncherVisible(int vis) {
    HWND list[] = {hBrandTitle, hBrandSub, hNavPc, hNavSettings, hTitlePc, hSubtitlePc,
                   hCardList, hListbox, hHostLabel, hHostEdit, hPinLabel, hPinEdit,
                   hConnectBtn, hStatusLabel, hTitleSettings, hCardVideo, hCardOptions,
                   hFpsCaption, hFpsTrack, hFpsLabel, hBrCaption, hBrTrack, hBrLabel,
                   hChkAudio, hChkNative, hChkV2, hBackBtn};
    int cmd = vis ? SW_SHOW : SW_HIDE;
    for (size_t i = 0; i < sizeof(list)/sizeof(list[0]); i++) {
        if (vis) {
            // Respect the active tab: only show the active page's controls.
            HWND stList[] = {hTitleSettings, hCardVideo, hCardOptions, hFpsCaption, hFpsTrack,
                             hFpsLabel, hBrCaption, hBrTrack, hBrLabel, hChkAudio, hChkNative,
                             hChkV2, hBackBtn};
            int isSettings = 0;
            for (size_t j = 0; j < sizeof(stList)/sizeof(stList[0]); j++)
                if (list[i] == stList[j]) isSettings = 1;
            if (isSettings != (g_tab == 1)) continue;
        }
        Show(list[i], cmd);
    }
}

static void StopSession(void) {
    if (g_backendProc) {
        TerminateProcess(g_backendProc, 0);
        CloseHandle(g_backendProc);
        g_backendProc = NULL;
    }
    if (g_backendStdin) {
        CloseHandle(g_backendStdin);
        g_backendStdin = NULL;
    }
    g_readerStop = 1;
    if (g_pipeHandle != INVALID_HANDLE_VALUE) CloseHandle(g_pipeHandle);
    EnterCriticalSection(&g_frameCS);
    free(g_frameBits);
    g_frameBits = NULL;
    g_frameW = g_frameH = 0;
    LeaveCriticalSection(&g_frameCS);
    g_videoMode = 0;
    Show(hDisconnectBtn, SW_HIDE);
    SetLauncherVisible(1);
    SetWindowTextW(g_hwnd, L"ParsRust");
    SetWindowTextW(hStatusLabel, L"Getrennt.");
    LayoutAll();
    InvalidateRect(g_hwnd, NULL, TRUE);
}

static void StartSession(void) {
    wchar_t host[256] = {0}, pin[128] = {0};
    GetWindowTextW(hHostEdit, host, 256);
    GetWindowTextW(hPinEdit, pin, 128);
    // Trim spaces
    while (*host == L' ') memmove(host, host + 1, (wcslen(host)) * sizeof(wchar_t));
    if (host[0] == 0) {
        SetWindowTextW(hStatusLabel, L"Bitte Host/IP eingeben oder Host aus der Liste waehlen.");
        return;
    }
    int fps = (int)SendMessageW(hFpsTrack, TBM_GETPOS, 0, 0);
    if (fps == 0) fps = 60;
    int br = (int)SendMessageW(hBrTrack, TBM_GETPOS, 0, 0);
    if (br == 0) br = 10;
    int audio = g_knobTarget[0] > 0.5f;
    int proto2 = g_knobTarget[2] > 0.5f;

    HANDLE stdinRead = NULL, stdinWrite = NULL;
    SECURITY_ATTRIBUTES saInherit;
    memset(&saInherit, 0, sizeof(saInherit));
    saInherit.nLength = sizeof(saInherit);
    saInherit.bInheritHandle = TRUE;
    if (!CreatePipe(&stdinRead, &stdinWrite, &saInherit, 0)) {
        SetWindowTextW(hStatusLabel, L"Backend-Start fehlgeschlagen (Pipe).");
        return;
    }
    // Backend log next to this exe.
    wchar_t logPath[MAX_PATH];
    wcscpy_s(logPath, MAX_PATH, g_backend);
    wchar_t *slash = wcsrchr(logPath, L'\\');
    if (slash) slash[1] = 0;
    wcscat_s(logPath, MAX_PATH, L"parsrust-ui-backend.log");
    HANDLE logFile = CreateFileW(logPath, GENERIC_WRITE, FILE_SHARE_READ, &saInherit,
                                 CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (logFile == INVALID_HANDLE_VALUE) logFile = GetStdHandle(STD_ERROR_HANDLE);

    wchar_t pipeName[64];
    wsprintfW(pipeName, L"parsrust-ui-%lu", GetCurrentProcessId());
    wchar_t cmd[2048];
    wsprintfW(cmd, L"\"%s\" client --host \"%s\" --pin \"%s\" --fps %d --bitrate-mbps %d %s %s --accept-host-key --frame-pipe %s --input-stdin",
              g_backend, host, pin, fps, br,
              audio ? L"" : L"--no-audio",
              proto2 ? L"" : L"--no-proto-v2",
              pipeName);
    STARTUPINFOW si;
    memset(&si, 0, sizeof(si));
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = stdinRead;
    si.hStdOutput = logFile;
    si.hStdError = logFile;
    PROCESS_INFORMATION pi;
    memset(&pi, 0, sizeof(pi));
    if (!CreateProcessW(NULL, cmd, NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi)) {
        CloseHandle(stdinRead);
        CloseHandle(stdinWrite);
        CloseHandle(logFile);
        SetWindowTextW(hStatusLabel, L"Backend-Start fehlgeschlagen (ParsRust.exe gefunden?).");
        return;
    }
    CloseHandle(stdinRead);
    CloseHandle(logFile);
    g_backendStdin = stdinWrite;
    g_backendProc = pi.hProcess;
    CloseHandle(pi.hThread);
    g_readerStop = 0;
    g_lastNx = g_lastNy = -1.0f;
    g_videoMode = 1;
    SetLauncherVisible(0);
    Show(hDisconnectBtn, SW_SHOW);
    SetWindowTextW(g_hwnd, L"ParsRust");
    wchar_t st[256];
    wsprintfW(st, L"Verbinde mit %s ...", host);
    SetWindowTextW(hStatusLabel, st);
    HANDLE th = CreateThread(NULL, 0, PipeReaderThread, NULL, 0, NULL);
    if (th) CloseHandle(th);
    InvalidateRect(g_hwnd, NULL, TRUE);
}

// ---------------- input mapping ----------------

static const char *VkToRemoteKey(UINT vk, char *buf, size_t bufsz) {
    switch (vk) {
        case VK_RETURN: return "enter";
        case VK_ESCAPE: return "escape";
        case VK_BACK: return "backspace";
        case VK_DELETE: return "delete";
        case VK_INSERT: return "insert";
        case VK_HOME: return "home";
        case VK_END: return "end";
        case VK_PRIOR: return "page_up";
        case VK_NEXT: return "page_down";
        case VK_UP: return "arrow_up";
        case VK_DOWN: return "arrow_down";
        case VK_LEFT: return "arrow_left";
        case VK_RIGHT: return "arrow_right";
        case VK_LCONTROL: return "control_left";
        case VK_RCONTROL: return "control_right";
        case VK_LSHIFT: return "shift_left";
        case VK_RSHIFT: return "shift_right";
        case VK_LMENU: return "alt_left";
        case VK_RMENU: return "alt_right";
        case VK_LWIN: return "meta_left";
        case VK_RWIN: return "meta_right";
        case VK_SPACE: return "space";
        case VK_TAB: return "tab";
        case VK_CAPITAL: return "caps_lock";
        case VK_OEM_MINUS: return "minus";
        case VK_OEM_PLUS: return "equal";
        case VK_OEM_4: return "bracket_left";
        case VK_OEM_6: return "bracket_right";
        case VK_OEM_1: return "semicolon";
        case VK_OEM_7: return "quote";
        case VK_OEM_5: return "backslash";
        case VK_OEM_COMMA: return "comma";
        case VK_OEM_PERIOD: return "period";
        case VK_OEM_2: return "slash";
        case VK_OEM_3: return "backquote";
        default: break;
    }
    if (vk >= VK_F1 && vk <= VK_F12) {
        _snprintf_s(buf, bufsz, _TRUNCATE, "f%u", vk - VK_F1 + 1);
        return buf;
    }
    if (vk >= '0' && vk <= '9') {
        _snprintf_s(buf, bufsz, _TRUNCATE, "num%u", vk - '0');
        return buf;
    }
    if (vk >= 'A' && vk <= 'Z') {
        buf[0] = (char)(vk - 'A' + 'a');
        buf[1] = 0;
        return buf;
    }
    return NULL;
}

static void VideoCoords(LPARAM lp, float *nx, float *ny) {
    POINT pt;
    pt.x = (short)LOWORD(lp);
    pt.y = (short)HIWORD(lp);
    RECT r = g_videoRect;
    if (r.right <= r.left || r.bottom <= r.top) {
        GetClientRect(g_hwnd, &r);
    }
    float x = (float)(pt.x - r.left) / (float)(r.right - r.left);
    float y = (float)(pt.y - r.top) / (float)(r.bottom - r.top);
    if (x < 0) x = 0; if (x > 1) x = 1;
    if (y < 0) y = 0; if (y > 1) y = 1;
    *nx = x;
    *ny = y;
}

static void SendMouseMove(LPARAM lp, int force) {
    float nx, ny;
    VideoCoords(lp, &nx, &ny);
    if (!force && g_lastNx >= 0 &&
        fabs(nx - g_lastNx) < 0.002f && fabs(ny - g_lastNy) < 0.002f) return;
    g_lastNx = nx;
    g_lastNy = ny;
    char buf[128];
    _snprintf_s(buf, sizeof(buf), _TRUNCATE,
                "{\"kind\":\"mouse_move\",\"x\":%.4f,\"y\":%.4f}", nx, ny);
    SendJsonLine(buf);
}

// ---------------- window procedure ----------------

static LRESULT CALLBACK WndProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_CREATE: {
        g_hwnd = hwnd;  // CreateCtrl() uses the global as parent — set it first!
        InitializeCriticalSection(&g_frameCS);
        ResolveBackendPath();
        g_fontTitle = CreateFontW(-28, 0, 0, 0, 600, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                  OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY,
                                  DEFAULT_PITCH, L"Segoe UI");
        g_fontBrand = CreateFontW(-22, 0, 0, 0, 600, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                  OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY,
                                  DEFAULT_PITCH, L"Segoe UI");
        g_fontBody = CreateFontW(-16, 0, 0, 0, 400, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                 OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY,
                                 DEFAULT_PITCH, L"Segoe UI");
        g_fontIcon = CreateFontW(-18, 0, 0, 0, 400, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                 OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY,
                                 DEFAULT_PITCH, L"Segoe MDL2 Assets");
        g_brushBg = CreateSolidBrush(C_BG);
        g_brushPanel = CreateSolidBrush(C_PANEL);
        g_brushEdit = CreateSolidBrush(C_EDIT);
        g_brushBlack = CreateSolidBrush(RGB(0, 0, 0));

        hBrandTitle = CreateCtrl(L"STATIC", L"ParsRust", 0, 20, 20, 220, 34, 710);
        hBrandSub = CreateCtrl(L"STATIC", L"Remote Desktop", 0, 20, 58, 220, 20, 711);
        hNavPc = CreateCtrl(L"BUTTON", L"Computers", BS_OWNERDRAW, 12, 104, 244, 42, ID_NAV_PC);
        hNavSettings = CreateCtrl(L"BUTTON", L"Einstellungen", BS_OWNERDRAW, 12, 154, 244, 42, ID_NAV_SETTINGS);
        SetWindowSubclass(hNavPc, NavButtonProc, SUBCLASS_NAV_BASE, ID_NAV_PC);
        SetWindowSubclass(hNavSettings, NavButtonProc, SUBCLASS_NAV_BASE + 1, ID_NAV_SETTINGS);

        hCardList = CreateCtrl(L"BUTTON", L"", BS_OWNERDRAW, 296, 112, 400, 196, ID_CARD_LIST);
        hCardVideo = CreateCtrl(L"BUTTON", L"", BS_OWNERDRAW, 296, 88, 400, 168, ID_CARD_VIDEO);
        hCardOptions = CreateCtrl(L"BUTTON", L"", BS_OWNERDRAW, 296, 272, 400, 132, ID_CARD_OPTIONS);

        hTitlePc = CreateCtrl(L"STATIC", L"Computers", 0, 296, 28, 600, 40, 700);
        hSubtitlePc = CreateCtrl(L"STATIC",
            L"Verbinde dich mit einem PC im LAN \u2014 Hosts werden automatisch gefunden.",
            0, 296, 74, 700, 22, 701);
        hListbox = CreateCtrl(L"LISTBOX", L"", WS_BORDER | LBS_NOTIFY, 308, 124, 376, 172, ID_LISTBOX);
        SetWindowTheme(hListbox, L"DarkMode_Explorer", NULL);
        hHostLabel = CreateCtrl(L"STATIC", L"Host / IP:", 0, 296, 324, 300, 18, 702);
        hHostEdit = CreateCtrl(L"EDIT", L"", WS_BORDER | ES_AUTOHSCROLL, 296, 346, 520, 30, ID_HOST_EDIT);
        hPinLabel = CreateCtrl(L"STATIC", L"PIN:", 0, 296, 392, 300, 18, 703);
        hPinEdit = CreateCtrl(L"EDIT", L"", WS_BORDER | ES_AUTOHSCROLL | ES_PASSWORD, 296, 414, 260, 30, ID_PIN_EDIT);
        hConnectBtn = CreateCtrl(L"BUTTON", L"Verbinden", BS_OWNERDRAW, 296, 462, 190, 38, ID_CONNECT);
        hStatusLabel = CreateCtrl(L"STATIC", L"Suche Hosts im LAN \u2026", 0, 296, 516, 700, 22, ID_STATUS);

        hTitleSettings = CreateCtrl(L"STATIC", L"Einstellungen", 0, 296, 28, 600, 40, 704);
        hFpsCaption = CreateCtrl(L"STATIC", L"Bildwiederholrate (FPS)", 0, 316, 106, 420, 20, 705);
        hFpsTrack = CreateCtrl(L"msctls_trackbar32", L"", 0, 316, 128, 420, 26, ID_FPS_TRACK);
        SetWindowTheme(hFpsTrack, L"DarkMode_Explorer", NULL);
        SendMessageW(hFpsTrack, TBM_SETRANGE, TRUE, MAKELONG(15, 120));
        SendMessageW(hFpsTrack, TBM_SETPOS, TRUE, 60);
        hFpsLabel = CreateCtrl(L"STATIC", L"FPS: 60", 0, 748, 130, 160, 22, ID_FPS_LABEL);
        hBrCaption = CreateCtrl(L"STATIC", L"Bitrate (Mbit/s)", 0, 316, 172, 420, 20, 706);
        hBrTrack = CreateCtrl(L"msctls_trackbar32", L"", 0, 316, 194, 420, 26, ID_BR_TRACK);
        SetWindowTheme(hBrTrack, L"DarkMode_Explorer", NULL);
        SendMessageW(hBrTrack, TBM_SETRANGE, TRUE, MAKELONG(1, 20));
        SendMessageW(hBrTrack, TBM_SETPOS, TRUE, 10);
        hBrLabel = CreateCtrl(L"STATIC", L"Bitrate: 10 Mbit/s", 0, 748, 196, 200, 22, ID_BR_LABEL);
        hChkAudio = CreateCtrl(L"BUTTON", L"Audio wiedergeben", BS_OWNERDRAW, 316, 290, 616, 30, ID_CHK_AUDIO);
        hChkNative = CreateCtrl(L"BUTTON", L"Native Sidebar verwenden", BS_OWNERDRAW, 316, 326, 616, 30, ID_CHK_NATIVE);
        hChkV2 = CreateCtrl(L"BUTTON", L"Verschl\u00FCsseltes Protokoll v2 (Noise)", BS_OWNERDRAW, 316, 362, 616, 30, ID_CHK_V2);
        hBackBtn = CreateCtrl(L"BUTTON", L"Zur\u00FCck", BS_OWNERDRAW, 296, 424, 160, 36, ID_BACK_BTN);
        hDisconnectBtn = CreateWindowExW(0, L"BUTTON", L"Trennen", WS_CHILD | BS_OWNERDRAW,
                                         12, 12, 150, 36, hwnd, (HMENU)(INT_PTR)ID_DISCONNECT, NULL, NULL);

        SendMessageW(hChkAudio, BM_SETCHECK, BST_CHECKED, 0);
        SendMessageW(hChkNative, BM_SETCHECK, BST_CHECKED, 0);
        SendMessageW(hChkV2, BM_SETCHECK, BST_CHECKED, 0);

        SetCtlFont(hTitlePc, g_fontTitle);
        SetCtlFont(hTitleSettings, g_fontTitle);
        SetCtlFont(hBrandTitle, g_fontBrand);
        HWND bodyList[] = {hSubtitlePc, hHostLabel, hPinLabel, hStatusLabel, hFpsCaption,
                           hBrCaption, hFpsLabel, hBrLabel, hListbox, hHostEdit, hPinEdit,
                           hConnectBtn, hChkAudio, hChkNative, hChkV2, hBackBtn,
                           hNavPc, hNavSettings, hBrandSub, hDisconnectBtn};
        for (size_t i = 0; i < sizeof(bodyList)/sizeof(bodyList[0]); i++)
            SetCtlFont(bodyList[i], g_fontBody);

        ShowTab(0);
        HANDLE th = CreateThread(NULL, 0, DiscoveryThread, hwnd, 0, NULL);
        if (th) CloseHandle(th);
        return 0;
    }
    case WM_ERASEBKGND: {
        RECT rc;
        GetClientRect(hwnd, &rc);
        FillRect((HDC)wp, &rc, g_videoMode ? g_brushBlack : g_brushBg);
        return 1;
    }
    case WM_PAINT: {
        if (!g_videoMode) return DefWindowProcW(hwnd, msg, wp, lp);
        PAINTSTRUCT ps;
        HDC hdc = BeginPaint(hwnd, &ps);
        RECT rc;
        GetClientRect(hwnd, &rc);
        FillRect(hdc, &rc, g_brushBlack);
        EnterCriticalSection(&g_frameCS);
        if (g_frameBits && g_frameW > 0 && g_frameH > 0) {
            int cw = rc.right - rc.left, ch = rc.bottom - rc.top;
            float scale = (float)cw / (float)g_frameW;
            float ys = (float)ch / (float)g_frameH;
            if (ys < scale) scale = ys;
            int dw = (int)(g_frameW * scale), dh = (int)(g_frameH * scale);
            int dx = (cw - dw) / 2, dy = (ch - dh) / 2;
            g_videoRect.left = dx;
            g_videoRect.top = dy;
            g_videoRect.right = dx + dw;
            g_videoRect.bottom = dy + dh;
            BITMAPINFO bmi;
            memset(&bmi, 0, sizeof(bmi));
            bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
            bmi.bmiHeader.biWidth = g_frameW;
            bmi.bmiHeader.biHeight = -(LONG)g_frameH;   // top-down rows
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            StretchDIBits(hdc, dx, dy, dw, dh, 0, 0, g_frameW, g_frameH,
                          g_frameBits, &bmi, DIB_RGB_COLORS, SRCCOPY);
        } else {
            GetClientRect(hwnd, &g_videoRect);
            SetBkColor(hdc, RGB(0, 0, 0));
            SetTextColor(hdc, C_MUTED);
            RECT tr = rc;
            DrawTextW(hdc, L"Verbinde \u2026", -1, &tr,
                      DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        LeaveCriticalSection(&g_frameCS);
        EndPaint(hwnd, &ps);
        return 0;
    }
    case WM_DRAWITEM: {
        LPDRAWITEMSTRUCT dis = (LPDRAWITEMSTRUCT)lp;
        switch (dis->CtlID) {
        case ID_NAV_PC: {
            int active = (g_tab == 0);
            DrawNavItem(dis->hDC, &dis->rcItem, active, g_hoverNav == ID_NAV_PC,
                        L"\uE80F", L"Computers");
            return TRUE;
        }
        case ID_NAV_SETTINGS: {
            int active = (g_tab == 1);
            DrawNavItem(dis->hDC, &dis->rcItem, active, g_hoverNav == ID_NAV_SETTINGS,
                        L"\uE713", L"Einstellungen");
            return TRUE;
        }
        case ID_CARD_LIST:
        case ID_CARD_VIDEO:
        case ID_CARD_OPTIONS:
            DrawCard(dis->hDC, &dis->rcItem);
            return TRUE;
        case ID_CONNECT:
            DrawPill(dis->hDC, &dis->rcItem, (dis->itemState & ODS_SELECTED) != 0,
                     L"Verbinden", 1);
            return TRUE;
        case ID_BACK_BTN:
            DrawPill(dis->hDC, &dis->rcItem, (dis->itemState & ODS_SELECTED) != 0,
                     L"Zur\u00FCck", 0);
            return TRUE;
        case ID_DISCONNECT:
            DrawPill(dis->hDC, &dis->rcItem, (dis->itemState & ODS_SELECTED) != 0,
                     L"Trennen", 0);
            return TRUE;
        case ID_CHK_AUDIO:
            DrawSwitch(dis->hDC, &dis->rcItem, L"Audio wiedergeben", g_knobPos[0]);
            return TRUE;
        case ID_CHK_NATIVE:
            DrawSwitch(dis->hDC, &dis->rcItem, L"Native Sidebar verwenden", g_knobPos[1]);
            return TRUE;
        case ID_CHK_V2:
            DrawSwitch(dis->hDC, &dis->rcItem,
                       L"Verschl\u00FCsseltes Protokoll v2 (Noise)", g_knobPos[2]);
            return TRUE;
        default:
            break;
        }
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    case WM_CTLCOLOREDIT: {
        HDC hdc = (HDC)wp;
        SetTextColor(hdc, C_TEXT);
        SetBkColor(hdc, C_EDIT);
        return (LRESULT)(INT_PTR)g_brushEdit;
    }
    case WM_CTLCOLORSTATIC: {
        HDC hdc = (HDC)wp;
        HWND child = (HWND)lp;
        if (child == hTitlePc || child == hTitleSettings || child == hBrandTitle)
            SetTextColor(hdc, C_TEXT);
        else if (child == hStatusLabel || child == hFpsLabel || child == hBrLabel)
            SetTextColor(hdc, C_ACCENT);
        else
            SetTextColor(hdc, C_MUTED);
        if (child == hFpsCaption || child == hBrCaption || child == hFpsLabel || child == hBrLabel) {
            SetBkColor(hdc, C_CARD);
            return (LRESULT)(INT_PTR)g_brushPanel;
        }
        SetBkColor(hdc, C_BG);
        return (LRESULT)(INT_PTR)g_brushBg;
    }
    case WM_CTLCOLORLISTBOX: {
        HDC hdc = (HDC)wp;
        SetTextColor(hdc, C_TEXT);
        SetBkColor(hdc, C_PANEL);
        return (LRESULT)(INT_PTR)g_brushPanel;
    }
    case WM_COMMAND: {
        UINT id = LOWORD(wp);
        UINT code = HIWORD(wp);
        if (id == ID_NAV_PC && code == BN_CLICKED) { ShowTab(0); return 0; }
        if (id == ID_NAV_SETTINGS && code == BN_CLICKED) { ShowTab(1); return 0; }
        if (id == ID_BACK_BTN && code == BN_CLICKED) { ShowTab(0); return 0; }
        if (id == ID_CONNECT && code == BN_CLICKED) { StartSession(); return 0; }
        if (id == ID_DISCONNECT && code == BN_CLICKED) { StopSession(); return 0; }
        if (id == ID_LISTBOX && code == LBN_SELCHANGE) {
            LRESULT sel = SendMessageW(hListbox, LB_GETCURSEL, 0, 0);
            if (sel >= 0 && sel < g_hostCount) SetWindowTextW(hHostEdit, g_hosts[sel].addr);
            return 0;
        }
        if ((id == ID_CHK_AUDIO || id == ID_CHK_NATIVE || id == ID_CHK_V2) && code == BN_CLICKED) {
            HWND chk = (HWND)lp;
            int idx = id == ID_CHK_AUDIO ? 0 : id == ID_CHK_NATIVE ? 1 : 2;
            LRESULT cur = SendMessageW(chk, BM_GETCHECK, 0, 0);
            int now = (cur == BST_CHECKED) ? BST_UNCHECKED : BST_CHECKED;
            SendMessageW(chk, BM_SETCHECK, now, 0);
            g_knobTarget[idx] = now == BST_CHECKED ? 1.0f : 0.0f;
            SetTimer(hwnd, TIMER_ANIM, 16, NULL);
            return 0;
        }
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    case WM_HSCROLL: {
        UINT code = LOWORD(wp);
        HWND track = (HWND)lp;
        if (code == TB_THUMBTRACK || code == TB_ENDSCROLL) {
            wchar_t buf[64];
            if (track == hFpsTrack) {
                wsprintfW(buf, L"FPS: %d", (int)SendMessageW(track, TBM_GETPOS, 0, 0));
                SetWindowTextW(hFpsLabel, buf);
            } else if (track == hBrTrack) {
                wsprintfW(buf, L"Bitrate: %d Mbit/s", (int)SendMessageW(track, TBM_GETPOS, 0, 0));
                SetWindowTextW(hBrLabel, buf);
            }
        }
        return 0;
    }
    case WM_TIMER: {
        if (wp == TIMER_ANIM) {
            if (g_animDx > 0) {
                g_animDx -= 4;
                if (g_animDx < 0) g_animDx = 0;
            }
            int knobsDone = 1;
            HWND chks[] = {hChkAudio, hChkNative, hChkV2};
            for (int i = 0; i < 3; i++) {
                float cur = g_knobPos[i], tgt = g_knobTarget[i];
                if (cur != tgt) {
                    float step = 0.25f;
                    g_knobPos[i] = cur < tgt ? (cur + step > tgt ? tgt : cur + step)
                                             : (cur - step < tgt ? tgt : cur - step);
                    knobsDone = 0;
                    if (chks[i]) InvalidateRect(chks[i], NULL, FALSE);
                }
            }
            LayoutAll();
            if (g_animDx == 0 && knobsDone) KillTimer(hwnd, TIMER_ANIM);
            return 0;
        }
        break;
    }
    case WM_SIZE:
        LayoutAll();
        if (g_videoMode) InvalidateRect(hwnd, NULL, FALSE);
        return 0;
    case WM_APP_DISCOVERED: {
        SendMessageW(hListbox, LB_RESETCONTENT, 0, 0);
        for (int i = 0; i < g_hostCount; i++) {
            wchar_t line[320];
            wsprintfW(line, L"%s  ->  %s", g_hosts[i].instance, g_hosts[i].addr);
            SendMessageW(hListbox, LB_ADDSTRING, 0, (LPARAM)line);
        }
        if (g_hostCount > 0) {
            SendMessageW(hListbox, LB_SETCURSEL, 0, 0);
            SetWindowTextW(hHostEdit, g_hosts[0].addr);
            wchar_t st[96];
            wsprintfW(st, L"%d Host(s) gefunden", g_hostCount);
            SetWindowTextW(hStatusLabel, st);
        } else {
            SetWindowTextW(hStatusLabel, L"Keine Hosts gefunden \u2013 IP manuell eintragen.");
        }
        return 0;
    }
    case WM_APP_PIPE_DONE:
        if (g_videoMode) {
            StopSession();
            SetWindowTextW(hStatusLabel, L"Verbindung getrennt.");
        }
        return 0;
    case WM_MOUSEMOVE:
        if (g_videoMode) { SendMouseMove(lp, 0); return 0; }
        return DefWindowProcW(hwnd, msg, wp, lp);
    case WM_LBUTTONDOWN:
    case WM_RBUTTONDOWN:
    case WM_MBUTTONDOWN:
    case WM_LBUTTONUP:
    case WM_RBUTTONUP:
    case WM_MBUTTONUP: {
        if (!g_videoMode) return DefWindowProcW(hwnd, msg, wp, lp);
        const char *btn = (msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP) ? "left"
                        : (msg == WM_RBUTTONDOWN || msg == WM_RBUTTONUP) ? "right" : "middle";
        int pressed = (msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN);
        if (pressed) SetCapture(hwnd);
        else ReleaseCapture();
        SendMouseMove(lp, 1);
        float nx, ny;
        VideoCoords(lp, &nx, &ny);
        char buf[192];
        _snprintf_s(buf, sizeof(buf), _TRUNCATE,
                    "{\"kind\":\"mouse_button\",\"button\":\"%s\",\"pressed\":%s,\"x\":%.4f,\"y\":%.4f}",
                    btn, pressed ? "true" : "false", nx, ny);
        SendJsonLine(buf);
        return 0;
    }
    case WM_MOUSEWHEEL: {
        if (!g_videoMode) return DefWindowProcW(hwnd, msg, wp, lp);
        float dy = (float)GET_WHEEL_DELTA_WPARAM(wp) / 120.0f;
        char buf[128];
        _snprintf_s(buf, sizeof(buf), _TRUNCATE,
                    "{\"kind\":\"mouse_wheel\",\"dx\":0.0,\"dy\":%.1f}", dy);
        SendJsonLine(buf);
        return 0;
    }
    case WM_KEYDOWN:
    case WM_SYSKEYDOWN:
    case WM_KEYUP:
    case WM_SYSKEYUP: {
        if (!g_videoMode) return DefWindowProcW(hwnd, msg, wp, lp);
        int pressed = (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN);
        char keybuf[32];
        const char *key = VkToRemoteKey((UINT)wp, keybuf, sizeof(keybuf));
        if (key) {
            char buf[128];
            _snprintf_s(buf, sizeof(buf), _TRUNCATE,
                        "{\"kind\":\"key\",\"key\":\"%s\",\"pressed\":%s}",
                        key, pressed ? "true" : "false");
            SendJsonLine(buf);
        }
        return 0;
    }
    case WM_CLOSE:
        if (g_videoMode) StopSession();
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        DeleteObject(g_fontTitle);
        DeleteObject(g_fontBrand);
        DeleteObject(g_fontBody);
        DeleteObject(g_fontIcon);
        DeleteObject(g_brushBg);
        DeleteObject(g_brushPanel);
        DeleteObject(g_brushEdit);
        DeleteObject(g_brushBlack);
        DeleteCriticalSection(&g_frameCS);
        PostQuitMessage(0);
        return 0;
    default:
        break;
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

int WINAPI wWinMain(HINSTANCE hInstance, HINSTANCE hPrev, PWSTR cmdLine, int showCmd) {
    (void)hPrev; (void)cmdLine;
    INITCOMMONCONTROLSEX icc;
    memset(&icc, 0, sizeof(icc));
    icc.dwSize = sizeof(icc);
    icc.dwICC = ICC_STANDARD_CLASSES | ICC_BAR_CLASSES;
    InitCommonControlsEx(&icc);
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = WndProc;
    wc.hInstance = hInstance;
    wc.lpszClassName = L"ParsRustUIC";
    wc.hCursor = LoadCursor(NULL, IDC_ARROW);
    if (!RegisterClassW(&wc)) return 1;
    g_hwnd = CreateWindowExW(0, L"ParsRustUIC", L"ParsRust",
                             WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT,
                             1020, 680, NULL, NULL, hInstance, NULL);
    if (!g_hwnd) return 1;
    ShowWindow(g_hwnd, showCmd);
    UpdateWindow(g_hwnd);
    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    return (int)msg.wParam;
}
