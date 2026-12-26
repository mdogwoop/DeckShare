#!/usr/bin/env python3
"""Offline loopback test for DeckShare's Decky plugin Python IPC bridge."""

import asyncio
import json
import os
import tempfile
from pathlib import Path

from main import Plugin


async def run_tests() -> None:
    with tempfile.TemporaryDirectory(prefix="deckshare-decky-ipc-") as tmp:
        sock_dir = Path(tmp) / "deckshare"
        sock_dir.mkdir(mode=0o700)
        sock_path = sock_dir / "control.sock"

        os.environ["XDG_RUNTIME_DIR"] = tmp
        plugin = Plugin()

        # 1. Idle fallback when no socket exists
        idle = await plugin.get_state()
        assert idle["active"] is False
        assert idle["phase"] == "idle"

        # 2. Live Unix socket mock mirroring deckshare-ipc NDJSON protocol
        state = {
            "active": True,
            "phase": "streaming",
            "game_title": "Split Fiction",
            "host_name": "mdogw",
            "players": [
                {"name": "mdogw", "slot": 1, "is_host": True, "is_self": False},
                {"name": "SteamDeck", "slot": 2, "is_host": False, "is_self": True},
            ],
            "capacity": 2,
            "audio_muted": False,
            "fps_overlay": True,
            "fps": 60.0,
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

        async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
            raw = await reader.readline()
            req = json.loads(raw.decode("utf-8"))
            cmd = req["cmd"]
            if cmd == "set-audio-muted":
                state["audio_muted"] = req["muted"]
            elif cmd == "set-fps-overlay":
                state["fps_overlay"] = req["enabled"]
            elif cmd == "set-controller-model":
                state["p1_model"] = req["model"]
            elif cmd == "set-nintendo-abxy":
                state["nintendo_abxy"] = req["enabled"]
            elif cmd == "disconnect":
                state["phase"] = "disconnecting"
            resp = {"status": "ok", "state": state}
            writer.write((json.dumps(resp) + "\n").encode("utf-8"))
            await writer.drain()
            writer.close()
            await writer.wait_closed()

        server = await asyncio.start_unix_server(handle, path=str(sock_path))
        try:
            got = await plugin.get_state()
            assert got["active"] is True
            assert got["game_title"] == "Split Fiction"

            got = await plugin.set_audio_muted(True)
            assert got["audio_muted"] is True

            got = await plugin.set_fps_overlay(False)
            assert got["fps_overlay"] is False

            got = await plugin.set_controller_model("p1", "pro")
            assert got["p1_model"] == "pro"

            got = await plugin.set_nintendo_abxy(False)
            assert got["nintendo_abxy"] is False

            got = await plugin.disconnect()
            assert got["phase"] == "disconnecting"
        finally:
            server.close()
            await server.wait_closed()

    print("decky-plugin Python IPC bridge tests passed (6/6)")


if __name__ == "__main__":
    asyncio.run(run_tests())
