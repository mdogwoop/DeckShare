"""Decky Loader thin backend for DeckShare.

Uses Python standard library only (zero third-party packages, zero root
privileges) to forward Quick Access Menu actions to the running DeckShare
Rust process over its owner-only Unix domain socket.
"""

import asyncio
import json
import os
from pathlib import Path
from typing import Any, Dict, List


def _candidate_sockets() -> List[Path]:
    paths: List[Path] = []
    xdg = os.environ.get("XDG_RUNTIME_DIR")
    if xdg:
        paths.append(Path(xdg) / "deckshare" / "control.sock")
    uid = os.getuid()
    paths.append(Path(f"/run/user/{uid}/deckshare/control.sock"))
    # Fallback for Decky services started with HOME=/home/deck
    home = Path(os.environ.get("DECKY_USER_HOME") or os.environ.get("HOME") or "/home/deck")
    paths.append(home / ".config" / "deckshare" / "cache" / "control.sock")
    seen = set()
    unique: List[Path] = []
    for p in paths:
        if p not in seen:
            seen.add(p)
            unique.append(p)
    return unique


def _idle_state() -> Dict[str, Any]:
    return {
        "active": False,
        "phase": "idle",
        "game_title": None,
        "host_name": None,
        "players": [],
        "capacity": 2,
        "audio_muted": False,
        "fps_overlay": True,
        "fps": 0.0,
        "video_width": 1280,
        "video_height": 720,
        "controller_profile": "default",
        "p1_model": "joycon-dual",
        "nintendo_abxy": True,
        "quick_menu_open": False,
        "decky_installed": True,
        "decky_plugin_installed": True,
        "error_message": None,
    }


async def _send_ipc(payload: Dict[str, Any]) -> Dict[str, Any]:
    last_err = None
    for sock_path in _candidate_sockets():
        if not sock_path.exists():
            continue
        try:
            reader, writer = await asyncio.wait_for(
                asyncio.open_unix_connection(str(sock_path)),
                timeout=1.0,
            )
            try:
                line = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
                writer.write(line)
                await asyncio.wait_for(writer.drain(), timeout=1.0)
                raw = await asyncio.wait_for(reader.readline(), timeout=1.5)
                if not raw:
                    continue
                resp = json.loads(raw.decode("utf-8"))
                if resp.get("status") == "ok" and isinstance(resp.get("state"), dict):
                    return resp["state"]
                return {**_idle_state(), "error_message": resp.get("message", "IPC error")}
            finally:
                writer.close()
                await writer.wait_closed()
        except Exception as exc:  # pragma: no cover - runtime socket fallback
            last_err = str(exc)
            continue

    state = _idle_state()
    if last_err:
        state["error_message"] = last_err
    return state


class Plugin:
    async def get_state(self) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "get-state"})

    async def set_audio_muted(self, muted: bool) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "set-audio-muted", "muted": bool(muted)})

    async def set_fps_overlay(self, enabled: bool) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "set-fps-overlay", "enabled": bool(enabled)})

    async def set_controller_model(self, slot: str, model: str) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "set-controller-model", "slot": slot, "model": model})

    async def set_nintendo_abxy(self, enabled: bool) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "set-nintendo-abxy", "enabled": bool(enabled)})

    async def disconnect(self) -> Dict[str, Any]:
        return await _send_ipc({"cmd": "disconnect"})

    async def _main(self) -> None:
        return None

    async def _unload(self) -> None:
        return None
