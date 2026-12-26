#!/usr/bin/env python3
"""Safely register DeckShare as a Non-Steam Game in Steam's binary shortcuts.vdf
and install a standard XDG desktop entry (~/.local/share/applications/deckshare.desktop).

Features:
- Pure Python standard library (zero third-party deps)
- Full binary VDF parser & writer with round-trip verification before atomic replace
- Automatic timestamped backup of existing shortcuts.vdf
- Deterministic Steam shortcut AppID calculation (CRC32 | 0x80000000)
- Idempotent update if DeckShare is already registered
- `--self-test` mode using a temporary directory (no real Steam files touched)
"""

from __future__ import annotations

import argparse
import os
import shutil
import struct
import sys
import tempfile
import time
import zlib
from pathlib import Path
from typing import Any, Dict, List, Tuple

TYPE_MAP = 0x00
TYPE_STR = 0x01
TYPE_INT = 0x02
TYPE_END = 0x08


def read_cstr(buf: bytes, pos: int) -> Tuple[str, int]:
    end = buf.index(b"\x00", pos)
    return buf[pos:end].decode("utf-8", errors="replace"), end + 1


def parse_vdf_map(buf: bytes, pos: int) -> Tuple[List[Tuple[int, str, Any]], int]:
    items: List[Tuple[int, str, Any]] = []
    n = len(buf)
    while pos < n:
        tag = buf[pos]
        pos += 1
        if tag == TYPE_END:
            return items, pos
        key, pos = read_cstr(buf, pos)
        if tag == TYPE_MAP:
            child, pos = parse_vdf_map(buf, pos)
            items.append((TYPE_MAP, key, child))
        elif tag == TYPE_STR:
            val, pos = read_cstr(buf, pos)
            items.append((TYPE_STR, key, val))
        elif tag == TYPE_INT:
            val = struct.unpack_from("<i", buf, pos)[0]
            pos += 4
            items.append((TYPE_INT, key, val))
        else:
            raise ValueError(f"unsupported binary VDF type byte 0x{tag:02x} at offset {pos - 1}")
    raise ValueError("unexpected EOF while parsing binary VDF map")


def parse_shortcuts_vdf(data: bytes) -> List[List[Tuple[int, str, Any]]]:
    if not data:
        return []
    root, pos = parse_vdf_map(data, 0)
    if pos != len(data):
        raise ValueError(f"trailing bytes in shortcuts.vdf ({len(data) - pos} bytes)")
    if len(root) != 1 or root[0][0] != TYPE_MAP or root[0][1].lower() != "shortcuts":
        raise ValueError("unexpected root structure in shortcuts.vdf")
    entries: List[List[Tuple[int, str, Any]]] = []
    for tag, _idx, val in root[0][2]:
        if tag != TYPE_MAP:
            raise ValueError("expected map entry under shortcuts")
        entries.append(val)
    return entries


def encode_vdf_map(items: List[Tuple[int, str, Any]]) -> bytes:
    out = bytearray()
    for tag, key, val in items:
        out.append(tag)
        out.extend(key.encode("utf-8") + b"\x00")
        if tag == TYPE_MAP:
            out.extend(encode_vdf_map(val))
        elif tag == TYPE_STR:
            out.extend(str(val).encode("utf-8") + b"\x00")
        elif tag == TYPE_INT:
            out.extend(struct.pack("<i", int(val)))
        else:
            raise ValueError(f"unsupported binary VDF type 0x{tag:02x}")
    out.append(TYPE_END)
    return bytes(out)


def encode_shortcuts_vdf(entries: List[List[Tuple[int, str, Any]]]) -> bytes:
    indexed = [(TYPE_MAP, str(i), entry) for i, entry in enumerate(entries)]
    return encode_vdf_map([(TYPE_MAP, "shortcuts", indexed)])


def compute_shortcut_appid(exe_quoted: str, app_name: str) -> int:
    crc = zlib.crc32((exe_quoted + app_name).encode("utf-8")) & 0xFFFFFFFF
    unsigned_id = (crc | 0x80000000) & 0xFFFFFFFF
    return struct.unpack("<i", struct.pack("<I", unsigned_id))[0]


def make_shortcut_entry(
    app_name: str,
    exe_path: str,
    start_dir: str,
    icon_path: str = "",
    launch_options: str = "",
) -> List[Tuple[int, str, Any]]:
    exe_quoted = f'"{exe_path}"'
    start_quoted = f'"{start_dir}"'
    appid = compute_shortcut_appid(exe_quoted, app_name)
    return [
        (TYPE_INT, "appid", appid),
        (TYPE_STR, "AppName", app_name),
        (TYPE_STR, "Exe", exe_quoted),
        (TYPE_STR, "StartDir", start_quoted),
        (TYPE_STR, "icon", icon_path),
        (TYPE_STR, "ShortcutPath", ""),
        (TYPE_STR, "LaunchOptions", launch_options),
        (TYPE_INT, "IsHidden", 0),
        (TYPE_INT, "AllowDesktopConfig", 1),
        (TYPE_INT, "AllowOverlay", 1),
        (TYPE_INT, "OpenVR", 0),
        (TYPE_INT, "Devkit", 0),
        (TYPE_STR, "DevkitGameID", ""),
        (TYPE_INT, "DevkitOverrideAppID", 0),
        (TYPE_INT, "LastPlayTime", 0),
        (TYPE_STR, "FlatpakAppID", ""),
        (TYPE_MAP, "tags", []),
    ]


def get_entry_field(entry: List[Tuple[int, str, Any]], field: str) -> Any:
    target = field.lower()
    for _tag, k, v in entry:
        if k.lower() == target:
            return v
    return None


def upsert_shortcut(
    vdf_path: Path,
    app_name: str,
    exe_path: str,
    start_dir: str,
    icon_path: str = "",
) -> Tuple[str, int, Path | None]:
    vdf_path.parent.mkdir(parents=True, exist_ok=True)
    backup_path: Path | None = None
    entries: List[List[Tuple[int, str, Any]]] = []
    if vdf_path.exists():
        raw = vdf_path.read_bytes()
        entries = parse_shortcuts_vdf(raw)
        ts = time.strftime("%Y%m%d-%H%M%S")
        backup_path = vdf_path.with_name(f"shortcuts.vdf.bak.{ts}")
        shutil.copy2(vdf_path, backup_path)

    new_entry = make_shortcut_entry(app_name, exe_path, start_dir, icon_path=icon_path)
    action = "added"
    replaced = False
    for i, existing in enumerate(entries):
        existing_name = str(get_entry_field(existing, "AppName") or "")
        existing_exe = str(get_entry_field(existing, "Exe") or "").strip('"')
        if existing_name == app_name or existing_exe == exe_path:
            entries[i] = new_entry
            action = "updated"
            replaced = True
            break
    if not replaced:
        entries.append(new_entry)

    encoded = encode_shortcuts_vdf(entries)
    # Round-trip verification before touching the destination file.
    verified = parse_shortcuts_vdf(encoded)
    assert len(verified) == len(entries), "round-trip entry count mismatch"

    tmp = vdf_path.with_name(f".shortcuts.vdf.tmp.{os.getpid()}")
    tmp.write_bytes(encoded)
    os.replace(tmp, vdf_path)
    return action, len(entries), backup_path


def write_desktop_entry(desktop_path: Path, app_name: str, exe_path: str, icon_path: str) -> None:
    desktop_path.parent.mkdir(parents=True, exist_ok=True)
    content = "\n".join(
        [
            "[Desktop Entry]",
            "Type=Application",
            f"Name={app_name}",
            "Comment=Nintendo Switch 2 local GameShare client for Steam Deck",
            f'Exec="{exe_path}"',
            f"Icon={icon_path}" if icon_path else "Icon=applications-games",
            "Terminal=false",
            "Categories=Game;",
            "",
        ]
    )
    desktop_path.write_text(content, encoding="utf-8")


def find_steam_userdata_configs(home: Path) -> List[Path]:
    candidates = [
        home / ".local" / "share" / "Steam" / "userdata",
        home / ".steam" / "steam" / "userdata",
    ]
    found: List[Path] = []
    seen = set()
    for base in candidates:
        if not base.is_dir():
            continue
        real_base = base.resolve()
        if real_base in seen:
            continue
        seen.add(real_base)
        for user_dir in sorted(real_base.iterdir()):
            if user_dir.is_dir() and user_dir.name.isdigit() and user_dir.name != "0":
                found.append(user_dir / "config" / "shortcuts.vdf")
    return found


def run_self_test() -> None:
    with tempfile.TemporaryDirectory(prefix="deckshare-vdf-test-") as tmp:
        vdf = Path(tmp) / "shortcuts.vdf"
        action1, count1, bak1 = upsert_shortcut(vdf, "DeckShare", "/opt/deckshare", "/opt")
        assert (action1, count1, bak1) == ("added", 1, None)

        # Add a second unrelated shortcut and ensure DeckShare update preserves it.
        entries = parse_shortcuts_vdf(vdf.read_bytes())
        entries.append(make_shortcut_entry("OtherApp", "/usr/bin/other", "/usr/bin"))
        vdf.write_bytes(encode_shortcuts_vdf(entries))

        action2, count2, bak2 = upsert_shortcut(vdf, "DeckShare", "/opt/deckshare-v2", "/opt")
        assert action2 == "updated" and count2 == 2 and bak2 is not None and bak2.exists()

        final = parse_shortcuts_vdf(vdf.read_bytes())
        names = [get_entry_field(e, "AppName") for e in final]
        assert names == ["DeckShare", "OtherApp"], f"unexpected names: {names}"
        assert get_entry_field(final[0], "Exe") == '"/opt/deckshare-v2"'

    print("shortcuts.vdf binary parser/writer self-test passed (4/4)")


def main() -> int:
    parser = argparse.ArgumentParser(description="Add DeckShare as a Non-Steam Game.")
    parser.add_argument("--self-test", action="store_true", help="Run offline loopback tests only.")
    parser.add_argument("--name", default="DeckShare", help="Shortcut display name.")
    parser.add_argument("--exe", help="Path to launcher executable.")
    parser.add_argument("--start-dir", help="Working directory for Steam shortcut.")
    parser.add_argument("--icon", default="", help="Optional PNG/SVG icon path.")
    parser.add_argument("--no-desktop", action="store_true", help="Skip XDG .desktop entry.")
    args = parser.parse_args()

    if args.self_test:
        run_self_test()
        return 0

    root = Path(__file__).resolve().parent.parent
    exe = str(Path(args.exe).resolve()) if args.exe else str((root / "scripts" / "launch-deckshare.sh").resolve())
    start_dir = str(Path(args.start_dir).resolve()) if args.start_dir else str(root)
    home = Path(os.environ.get("HOME", "/home/deck"))

    configs = find_steam_userdata_configs(home)
    if not configs:
        print("error: no Steam userdata directories found under ~/.local/share/Steam/userdata", file=sys.stderr)
        return 1

    for vdf_path in configs:
        action, count, bak = upsert_shortcut(vdf_path, args.name, exe, start_dir, icon_path=args.icon)
        bak_note = f" (backup: {bak.name})" if bak else ""
        print(f"{action} `{args.name}` in {vdf_path} (total shortcuts: {count}){bak_note}")

    if not args.no_desktop:
        desktop = home / ".local" / "share" / "applications" / "deckshare.desktop"
        write_desktop_entry(desktop, args.name, exe, args.icon)
        print(f"wrote desktop entry {desktop}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
