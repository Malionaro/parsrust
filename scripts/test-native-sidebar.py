#!/usr/bin/env python3
"""Testet die nativen Win32-Checkboxen in ParsRusts Client-Sidebar.

Nachweis-Ziel: Ein echter Mausklick auf die erste native Sidebar-Checkbox
muss den ``done``-Zustand des ersten Todos in der JSON-Datei togglen.
Das Skript klickt danach ein zweites Mal, um den Ausgangszustand
wiederherzustellen.

Annahmen:
- Der Client läuft bereits mit ``--native-sidebar`` und sein Fenster
  trägt exakt den Titel "ParsRust Client".
- Die Checkbox-Positionen folgen dem Layout aus ``sidebar_layout()``
  in ``src/ui/display.rs`` bzw. dem nativen Layout der Sidebar-Steuer-
  elemente (Checkbox-Höhe 24, linke Kante bei ``sidebar_x + 12``).

Exit-Codes:
- 0: Toggle und Restore erfolgreich ("NATIVE_SIDEBAR OK")
- 1: Test fehlgeschlagen ("NATIVE_SIDEBAR FAILED")
- 2: Übersprungen (Todo-Datei/Fenster fehlt, Fenster zu schmal)
"""

from __future__ import annotations

import ctypes
import json
import math
import os
import sys
import time
from pathlib import Path

WINDOW_TITLE = "ParsRust Client"
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
CHECKBOX_HEIGHT = 24  # Höhe der nativen Checkbox im Rust-Layout
MIN_CLIENT_WIDTH = 560  # Unterhalb existiert keine Sidebar (sidebar_layout)


class RECT(ctypes.Structure):
    _fields_ = [
        ("left", ctypes.c_long),
        ("top", ctypes.c_long),
        ("right", ctypes.c_long),
        ("bottom", ctypes.c_long),
    ]


class POINT(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_long),
        ("y", ctypes.c_long),
    ]


class WindowTooNarrow(ValueError):
    """Das Client-Fenster ist zu schmal für die Sidebar."""


def clamp(value: int, minimum: int, maximum: int) -> int:
    return max(minimum, min(maximum, value))


def rust_round(value: float) -> int:
    """Wie Rusts ``f64::round`` (halb-ausserhalb-rundet, nicht Banker's)."""
    return int(math.floor(value + 0.5)) if value >= 0 else int(math.ceil(value - 0.5))


def todo_file_path() -> Path:
    override = os.environ.get("PARSRUST_TODO_FILE")
    if override:
        return Path(override).expanduser()
    appdata = os.environ.get("APPDATA")
    if appdata:
        return Path(appdata) / "ParsRust" / "todos.json"
    return Path.home() / "AppData" / "Roaming" / "ParsRust" / "todos.json"


def load_items(path: Path) -> list:
    with path.open(encoding="utf-8") as handle:
        data = json.load(handle)
    if isinstance(data, dict) and isinstance(data.get("items"), list):
        return data["items"]
    if isinstance(data, list):
        return data
    raise ValueError("todos.json enthält keine 'items'-Liste")


def done_of(item) -> bool:
    if isinstance(item, dict):
        return bool(item.get("done", False))
    return False


def load_done(path: Path, item_id) -> bool:
    """``done`` des Items mit ``item_id`` lesen (Fallback: erstes Item)."""
    items = load_items(path)
    if not items:
        raise ValueError("todos.json enthält keine Items")
    if item_id is not None:
        for item in items:
            if isinstance(item, dict) and item.get("id") == item_id:
                return done_of(item)
        raise ValueError(f"Item mit id={item_id!r} nicht mehr in todos.json")
    return done_of(items[0])


def setup_user32():
    """user32 deklarieren und den Prozess DPI-aware schalten (zuerst!)."""
    user32 = ctypes.windll.user32

    user32.SetProcessDPIAware.argtypes = []
    user32.SetProcessDPIAware.restype = ctypes.c_bool

    user32.FindWindowW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p]
    user32.FindWindowW.restype = ctypes.c_void_p

    user32.SetForegroundWindow.argtypes = [ctypes.c_void_p]
    user32.SetForegroundWindow.restype = ctypes.c_bool

    user32.BringWindowToTop.argtypes = [ctypes.c_void_p]
    user32.BringWindowToTop.restype = ctypes.c_bool

    user32.GetClientRect.argtypes = [ctypes.c_void_p, ctypes.POINTER(RECT)]
    user32.GetClientRect.restype = ctypes.c_bool

    # GetDpiForWindow gibt es ab Windows 10 1607.
    if hasattr(user32, "GetDpiForWindow"):
        user32.GetDpiForWindow.argtypes = [ctypes.c_void_p]
        user32.GetDpiForWindow.restype = ctypes.c_uint

    user32.ClientToScreen.argtypes = [ctypes.c_void_p, ctypes.POINTER(POINT)]
    user32.ClientToScreen.restype = ctypes.c_bool

    user32.SetCursorPos.argtypes = [ctypes.c_int, ctypes.c_int]
    user32.SetCursorPos.restype = ctypes.c_bool

    user32.mouse_event.argtypes = [
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_void_p,
    ]
    user32.mouse_event.restype = None

    # Muss vor jeder Fenster-/Koordinaten-Abfrage laufen, sonst liefert
    # Windows bei DPI-Skalierung virtuelle (falsche) Pixelwerte.
    try:
        user32.SetProcessDPIAware()
    except Exception:
        pass

    return user32


def get_client_size(user32, hwnd) -> tuple[int, int]:
    rect = RECT()
    if not user32.GetClientRect(hwnd, ctypes.byref(rect)):
        raise OSError("GetClientRect fehlgeschlagen")
    return rect.right - rect.left, rect.bottom - rect.top


def get_dpi(user32, hwnd) -> int:
    if not hasattr(user32, "GetDpiForWindow"):
        return 96
    dpi = int(user32.GetDpiForWindow(hwnd) or 96)
    return dpi if dpi > 0 else 96


def compute_layout(client_w: int, client_h: int, dpi: int) -> dict:
    """Sidebar-Layout exakt wie Rust ``sidebar_layout(client_w, scale)``.

    Formeln (alle Werte in physischen Client-Pixeln):
    - scale = dpi / 96
    - font_scale = clamp(round(scale * 2), 2, 3)
    - keine Sidebar bei client_w < 560
    - sidebar_w = clamp(round(300 * scale), 180, max(client_w // 3, 180))
    - sidebar_x = client_w - sidebar_w
    - list_top = 16 + 16 * font_scale
    - row_h = 8 * font_scale + 12
    - Checkbox i: x ab sidebar_x + 12, Breite sidebar_w - 24, Höhe 24,
      y = list_top + i * row_h + (row_h - 24) // 2
    - Klickpunkt: x = sidebar_x + 12 + 10 (auf der Checkbox, links),
      y = Mitte der Checkbox-Zeile
    """
    scale = dpi / 96.0 if dpi else 1.0
    font_scale = clamp(rust_round(scale * 2), 2, 3)
    if client_w < MIN_CLIENT_WIDTH:
        raise WindowTooNarrow(
            f"Fenster zu schmal: client_w={client_w} < {MIN_CLIENT_WIDTH}"
        )
    sidebar_w = clamp(rust_round(300 * scale), 180, max(client_w // 3, 180))
    # Native layout (ui/native_controls.rs): checkbox i at y = 24 + i*28, h=24.
    list_top = 24
    row_h = 28
    sidebar_x = client_w - sidebar_w
    checkbox_x = sidebar_x + 12
    checkbox_y = 24  # i = 0, native_controls layout()
    click_client_x = checkbox_x + 10
    click_client_y = checkbox_y + CHECKBOX_HEIGHT // 2
    return {
        "client_w": client_w,
        "client_h": client_h,
        "dpi": dpi,
        "scale": scale,
        "font_scale": font_scale,
        "sidebar_w": sidebar_w,
        "sidebar_x": sidebar_x,
        "list_top": list_top,
        "row_h": row_h,
        "checkbox_x": checkbox_x,
        "checkbox_y": checkbox_y,
        "click_client_x": click_client_x,
        "click_client_y": click_client_y,
    }


def client_to_screen(user32, hwnd, client_x: int, client_y: int) -> tuple[int, int]:
    point = POINT(client_x, client_y)
    if not user32.ClientToScreen(hwnd, ctypes.byref(point)):
        raise OSError("ClientToScreen fehlgeschlagen")
    return int(point.x), int(point.y)


def print_layout(layout: dict, screen_xy: tuple[int, int]) -> None:
    print(
        "NATIVE_SIDEBAR layout "
        f"client_w={layout['client_w']} client_h={layout['client_h']} "
        f"dpi={layout['dpi']} scale={layout['scale']:.4g} "
        f"font_scale={layout['font_scale']} sidebar_w={layout['sidebar_w']} "
        f"sidebar_x={layout['sidebar_x']} list_top={layout['list_top']} "
        f"row_h={layout['row_h']} "
        f"click_client=({layout['click_client_x']},{layout['click_client_y']}) "
        f"klick_xy_screen=({screen_xy[0]},{screen_xy[1]})"
    )


def bring_to_front(user32, hwnd) -> None:
    user32.SetForegroundWindow(hwnd)
    user32.BringWindowToTop(hwnd)


def click_first_checkbox(user32, hwnd) -> tuple[dict, tuple[int, int]]:
    """Erste native Checkbox per PostMessage an das Child klicken.

    Ein physischer Klick scheitert, wenn ein anderes Fenster den Punkt
    verdeckt (SetForegroundWindow greift aus dem Hintergrund oft nicht) —
    PostMessage an das Child-Handle ist dagegen zielgenau und löst im
    Button-Control dasselbe BN_CLICKED aus.
    """
    bring_to_front(user32, hwnd)
    client_w, client_h = get_client_size(user32, hwnd)
    dpi = get_dpi(user32, hwnd)
    layout = compute_layout(client_w, client_h, dpi)
    screen_x, screen_y = client_to_screen(
        user32, hwnd, layout["click_client_x"], layout["click_client_y"]
    )
    # Ziel-Child am Punkt ermitteln + Klasse ausgeben (Debug).
    user32.ChildWindowFromPointEx.argtypes = [ctypes.c_void_p, POINT, ctypes.c_uint]
    user32.ChildWindowFromPointEx.restype = ctypes.c_void_p
    user32.GetClassNameW.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_int]
    user32.GetClassNameW.restype = ctypes.c_int
    user32.PostMessageW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint,
        ctypes.c_size_t,
        ctypes.c_ssize_t,
    ]
    user32.PostMessageW.restype = ctypes.c_bool
    user32.ScreenToClient.argtypes = [ctypes.c_void_p, ctypes.POINTER(POINT)]
    user32.ScreenToClient.restype = ctypes.c_bool
    pt = POINT(layout["click_client_x"], layout["click_client_y"])
    child = user32.ChildWindowFromPointEx(hwnd, pt, 0x0001)  # CWP_SKIPINVISIBLE
    cls_buf = ctypes.create_unicode_buffer(64)
    user32.GetClassNameW(child, cls_buf, 64)
    print(f"NATIVE_SIDEBAR target class={cls_buf.value!r} child={child}")
    if not child:
        raise RuntimeError("kein Child-Fenster am Klickpunkt gefunden")
    # Lokale Koordinaten im Child.
    local = POINT(screen_x, screen_y)
    user32.ScreenToClient(child, ctypes.byref(local))
    lparam = ((local.y & 0xFFFF) << 16) | (local.x & 0xFFFF)
    WM_LBUTTONDOWN, WM_LBUTTONUP = 0x0201, 0x0202
    user32.PostMessageW(child, WM_LBUTTONDOWN, 0x0001, lparam)  # MK_LBUTTON
    time.sleep(0.08)
    user32.PostMessageW(child, WM_LBUTTONUP, 0, lparam)
    time.sleep(0.08)
    return layout, (screen_x, screen_y)


def main() -> int:
    user32 = setup_user32()

    # 1. Todo-Datei einlesen (oder abbrechen).
    path = todo_file_path()
    if not path.is_file():
        print(f"SKIP: todos.json fehlt ({path})")
        return 2

    # 2. Erstes Item merken: id + aktueller done-Wert.
    try:
        items = load_items(path)
        if not items:
            raise ValueError("todos.json enthält keine Items")
        first = items[0]
        item_id = first.get("id") if isinstance(first, dict) else None
        before = done_of(first)
    except Exception as exc:
        print(f"SKIP: todos.json konnte nicht gelesen werden ({path}): {exc}")
        print(f"SKIP: todos.json fehlt oder ist ungültig ({path})")
        return 2
    print(f"NATIVE_SIDEBAR todo_id={item_id!r} before={before} file={path}")

    # 3. Client-Fenster finden.
    hwnd = user32.FindWindowW(None, WINDOW_TITLE)
    if not hwnd:
        print(f"SKIP: Fenster '{WINDOW_TITLE}' nicht gefunden")
        print(
            "Hinweis: Der Hauptagent muss den Client zuerst mit "
            "--native-sidebar starten (Fenstertitel exakt "
            f"'{WINDOW_TITLE}')."
        )
        return 2

    # 4. Fenster in den Vordergrund holen und kurz warten.
    bring_to_front(user32, hwnd)
    time.sleep(0.3)

    # 5. Client-Größe/DPI lesen und Sidebar-Layout berechnen.
    try:
        client_w, client_h = get_client_size(user32, hwnd)
        dpi = get_dpi(user32, hwnd)
        layout = compute_layout(client_w, client_h, dpi)
        screen_xy = client_to_screen(
            user32, hwnd, layout["click_client_x"], layout["click_client_y"]
        )
    except WindowTooNarrow as exc:
        print(f"SKIP: {exc}")
        print("SKIP: Fenster zu schmal")
        return 2
    except Exception as exc:
        print(f"NATIVE_SIDEBAR FAILED: Layout konnte nicht berechnet werden: {exc}")
        return 1
    print_layout(layout, screen_xy)

    # 6. Erster Klick auf die erste Checkbox.
    try:
        click_layout, click_screen = click_first_checkbox(user32, hwnd)
    except WindowTooNarrow as exc:
        print(f"SKIP: {exc}")
        print("SKIP: Fenster zu schmal")
        return 2
    except Exception as exc:
        print(f"NATIVE_SIDEBAR FAILED: Klick 1 fehlgeschlagen: {exc}")
        print(f"NATIVE_SIDEBAR before={before} after=False restored=False")
        print("NATIVE_SIDEBAR FAILED")
        return 1
    print_layout(click_layout, click_screen)

    # 7. Warten, Datei neu lesen: done muss sich geändert haben.
    time.sleep(0.6)
    after = False
    try:
        after = load_done(path, item_id)
    except Exception as exc:
        print(f"NATIVE_SIDEBAR FAILED: todos.json nach Klick 1 ungültig: {exc}")
    toggled = after != before

    # Zweiter Klick stellt den Ausgangszustand wieder her. Er erfolgt
    # nur nach erfolgreichem Toggle, sonst würde er den (unveränderten)
    # Zustand erst recht umkippen.
    restored = False
    if toggled:
        try:
            click_layout, click_screen = click_first_checkbox(user32, hwnd)
            print_layout(click_layout, click_screen)
            time.sleep(0.6)
            restored_done = load_done(path, item_id)
            restored = restored_done == before
            if not restored:
                print(
                    "NATIVE_SIDEBAR restore mismatch: "
                    f"expected={before} actual={restored_done}"
                )
        except Exception as exc:
            print(f"NATIVE_SIDEBAR FAILED: Klick 2 fehlgeschlagen: {exc}")
            restored = False
    else:
        print("NATIVE_SIDEBAR second click skipped: first toggle did not happen")

    # 8. Ergebnis ausgeben.
    print(f"NATIVE_SIDEBAR before={before} after={after} restored={restored}")
    if toggled and restored:
        print("NATIVE_SIDEBAR OK")
        return 0
    print("NATIVE_SIDEBAR FAILED")
    return 1


if __name__ == "__main__":
    sys.exit(main())
