#!/usr/bin/env python3
"""Controlled thin Python LDN backend for DeckShare.

Runs strictly under root-owned `deckshare-wifi-helper` via `/usr/bin/python3 -I`.
All output is emitted as newline-delimited JSON matching `deckshare_wifi::protocol::HelperEvent`.
Never prints keys, passphrases, or raw secrets.
"""
from __future__ import annotations

import array
import contextlib
from ipaddress import IPv4Address, IPv4Interface
import json
import os
from pathlib import Path
import pwd
import re
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import time

SYS_NET = Path("/sys/class/net")
CATALOG = {
    "0400CA40208C8000": "Split Fiction (双影奇境)",
    "0400D5302788C000": "It Takes Two (双人成行)",
}


def emit(event: str, **payload) -> None:
    obj = {"event": event, **payload}
    with contextlib.suppress(BrokenPipeError, OSError):
        sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
        sys.stdout.flush()


def log(level: str, target: str, msg: str, **fields) -> None:
    emit("log", level=level, target=target, msg=msg, fields=fields)


def run_cmd(*args: str, timeout: int = 6) -> str:
    env = {**os.environ, "LC_ALL": "C"} if args[0] == "nmcli" else None
    return subprocess.check_output(list(args), text=True, timeout=timeout, env=env).strip()


def add_vendor_paths() -> None:
    py_dir = Path(os.environ.get("DECKSHARE_PY_DIR") or Path(__file__).resolve().parent)
    vendor_paths = [
        py_dir / "vendor",
        py_dir / "vendor/deps",
        py_dir / "vendor/ldn-0.0.22",
    ]
    for p in reversed(vendor_paths):
        if p.is_dir():
            s = str(p)
            if s not in sys.path:
                sys.path.insert(0, s)


def load_ldn_runtime(keys_path: Path, invoking_uid: int):
    add_vendor_paths()
    try:
        import ldn
        import trio
    except ModuleNotFoundError as exc:
        raise RuntimeError(
            f"Missing Python LDN dependency `{exc.name}`; re-run `sudo deckshare setup install --ldn-vendor <path>`"
        ) from None

    import logging
    logging.disable(logging.CRITICAL)

    keys = read_keys_checked(ldn, keys_path, invoking_uid)
    return ldn, trio, keys


def check_owner_private_file(path: Path, uid: int, min_len: int, max_len: int) -> bytes:
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(os.fspath(path), flags)
    try:
        meta = os.fstat(fd)
        if not stat.S_ISREG(meta.st_mode):
            raise ValueError(f"Expected regular file: {path}")
        if uid > 0 and meta.st_uid != uid:
            raise ValueError(f"File not owned by invoking user: {path}")
        if meta.st_mode & 0o077:
            raise ValueError(f"Unsafe permissions on {path}; expected 0600")
        data = os.read(fd, max_len + 1)
        if not min_len <= len(data) <= max_len:
            raise ValueError(f"Invalid size ({len(data)} bytes) for {path}")
        return data
    finally:
        os.close(fd)


def read_keys_checked(ldn, path: Path, uid: int):
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(os.fspath(path), flags)
    try:
        meta = os.fstat(fd)
        if not stat.S_ISREG(meta.st_mode) or (uid > 0 and meta.st_uid != uid) or (meta.st_mode & 0o077):
            raise ValueError("prod.keys must be an owner-only (0600) regular file")
        if meta.st_size > 4 * 1024 * 1024:
            raise ValueError("prod.keys is too large")
        keys = ldn.load_keys(f"/proc/self/fd/{fd}")
        if not keys:
            raise ValueError("prod.keys contains no usable keys")
        return keys
    finally:
        os.close(fd)


def active_nm_connection_uuid(dev: str) -> str | None:
    try:
        out = run_cmd("nmcli", "-t", "-f", "UUID,DEVICE", "connection", "show", "--active")
    except Exception:
        return None
    for line in out.splitlines():
        parts = line.rsplit(":", 1)
        if len(parts) == 2 and parts[1].strip() == dev and parts[0].strip():
            return parts[0].strip()
    return None


def check_radio_preconditions(dev: str, allow_no_ethernet: bool) -> str | None:
    """Validate radio safety policy.

    Returns the active NetworkManager connection UUID to temporarily disconnect
    and restore on exit when `allow_no_ethernet` is explicitly enabled.
    """
    try:
        if not allow_no_ethernet:
            devices = run_cmd("nmcli", "-t", "-f", "TYPE,STATE", "device")
            if "ethernet:connected" not in devices.splitlines():
                raise RuntimeError("Active wired Ethernet is required for safety; pass --allow-no-ethernet to override")
        state = run_cmd("nmcli", "-g", "GENERAL.STATE", "device", "show", dev)
    except (OSError, subprocess.SubprocessError) as exc:
        raise RuntimeError(f"Cannot verify NetworkManager state for {dev}: {exc}") from exc
    code = state.split(maxsplit=1)[:1]
    if code and code[0] in {"10", "20", "30"}:
        return None
    if not allow_no_ethernet or not code or code[0] != "100":
        raise RuntimeError(f"Wireless interface {dev} must be disconnected first (nmcli state: {state!r})")
    uuid = active_nm_connection_uuid(dev)
    if not uuid:
        raise RuntimeError(f"Cannot identify the active connection to restore on {dev}")
    return uuid


@contextlib.contextmanager
def radio_guard(phy: str, temp_names: tuple[str, ...], dev: str, allow_no_ethernet: bool):
    saved_nm_uuid = check_radio_preconditions(dev, allow_no_ethernet)
    for name in temp_names:
        if (SYS_NET / name).exists():
            raise RuntimeError(f"Temporary interface `{name}` already exists")
    was_up = bool(int((SYS_NET / dev / "flags").read_text(), 16) & 1)
    failures = []

    def restore(*args):
        try:
            run_cmd(*args, timeout=30 if args[0] == "nmcli" else 6)
        except (OSError, subprocess.SubprocessError) as exc:
            failures.append(f"{args[0]}: {exc}")
            log("ERROR", "deckshare::wifi::ldn", "Radio cleanup failed", interface=dev, error=str(exc))

    with contextlib.ExitStack() as stack:
        if saved_nm_uuid is not None:
            stack.callback(restore, "nmcli", "connection", "up", "uuid", saved_nm_uuid, "ifname", dev)
        if was_up or saved_nm_uuid is not None:
            stack.callback(restore, "ip", "link", "set", dev, "up")
        if saved_nm_uuid is not None:
            log("INFO", "deckshare::wifi::ldn", "Temporarily disconnecting Wi-Fi for GameShare", interface=dev)
            run_cmd("nmcli", "device", "disconnect", dev)
            time.sleep(0.35)
        if was_up:
            run_cmd("ip", "link", "set", dev, "down")
        try:
            yield
        finally:
            for name in temp_names:
                p = SYS_NET / name / "phy80211"
                if p.exists() and p.resolve().name == phy:
                    stack.callback(restore, "iw", "dev", name, "del")
    if failures:
        raise RuntimeError(f"Radio cleanup incomplete for {dev}: " + "; ".join(failures))
    log("INFO", "deckshare::wifi::ldn", "Temporary radio interfaces cleaned up", interface=dev)


def available_ldn_channels(ldn, phy: str) -> list[int]:
    text = run_cmd("iw", "phy", phy, "info")
    enabled = set()
    for line in text.splitlines():
        m = re.search(r"(\d+)(?:[.]0)? MHz \[(\d+)\]", line)
        if m and "disabled" not in line:
            enabled.add((int(m[2]), int(m[1])))
    return [ch for ch, freq in ldn.wlan.Channels.items() if (ch, freq) in enabled]


def decode_matching_info(app_data: bytes) -> dict | None:
    if len(app_data) <= 68 or app_data[64:68] != b"\x28\xb5\x2f\xfd":
        return None
    try:
        from compression import zstd
        body = zstd.ZstdDecompressor(
            options={zstd.DecompressionParameter.window_log_max: 20}
        ).decompress(app_data[64:], max_length=65537)
    except Exception:
        return None
    if len(body) > 65536 or len(body) < 16:
        return None
    try:
        return _parse_room_fb(body)
    except Exception:
        return None


def _fb_table(buf: bytes, pos: int):
    rel, = struct.unpack_from("<i", buf, pos)
    vt = pos - rel
    vlen, size = struct.unpack_from("<HH", buf, vt)
    return pos, size, vt, vlen


def _fb_field(buf: bytes, tbl, idx: int, width: int):
    pos, size, vt, vlen = tbl
    if 6 + 2 * idx > vlen:
        return None
    off, = struct.unpack_from("<H", buf, vt + 4 + 2 * idx)
    if off < 4 or off + width > size:
        return None
    return pos + off


def _parse_room_fb(buf: bytes) -> dict | None:
    root_pos, = struct.unpack_from("<I", buf, 0)
    root = _fb_table(buf, root_pos)
    tag_p = _fb_field(buf, root, 1, 1)
    ref_p = _fb_field(buf, root, 2, 4)
    if tag_p is None or ref_p is None or buf[tag_p] != 1:
        return None
    delta, = struct.unpack_from("<I", buf, ref_p)
    room = _fb_table(buf, ref_p + delta)

    def u8(i, default=0):
        p = _fb_field(buf, room, i, 1)
        return buf[p] if p is not None else default

    def u16(i, default=0):
        p = _fb_field(buf, room, i, 2)
        return struct.unpack_from("<H", buf, p)[0] if p is not None else default

    def u32(i, default=0):
        p = _fb_field(buf, room, i, 4)
        return struct.unpack_from("<I", buf, p)[0] if p is not None else default

    def u64(i, default=0):
        p = _fb_field(buf, room, i, 8)
        return struct.unpack_from("<Q", buf, p)[0] if p is not None else default

    port = u16(2, 0)
    title_u64 = u64(5, 0)
    host_p = _fb_field(buf, room, 7, 16)
    if not port or not title_u64 or host_p is None:
        return None
    app_id = f"{title_u64:016X}"
    host_ref = buf[host_p:host_p + 16]
    if not any(host_ref):
        return None
    return {
        "app_id": app_id,
        "variant": u8(6, 0),
        "control_port": port,
        "width": u32(15, 0),
        "height": u32(16, 0),
        "fps": u32(17, 0),
        "host_ref": host_ref,
    }


def is_eligible_room(room, channel_filter, capacity_filter) -> bool:
    if room.protocol != 3 or room.version != 4 or room.accept_policy != 0:
        return False
    if channel_filter is not None and room.channel != channel_filter:
        return False
    if capacity_filter is not None and room.max_participants != capacity_filter:
        return False
    if not (2 <= room.max_participants <= 8 and 0 < room.num_participants < room.max_participants):
        return False
    if not (0 < len(room.application_data) <= 384):
        return False
    return bool(room.participants) and room.participants[0].connected and room.participants[0].name == b"lrp:host"


def verify_kernel_link(iface: str, local_ip: str, peer_ip: str) -> bool:
    own, host = IPv4Address(local_ip), IPv4Address(peer_ip)
    if not own.is_link_local or not host.is_link_local or own == host:
        return False
    addr_rows = json.loads(run_cmd("/usr/bin/ip", "-j", "-4", "address", "show", "dev", iface))
    if len(addr_rows) != 1 or "UP" not in addr_rows[0].get("flags", []):
        return False
    has_addr = False
    for info in addr_rows[0].get("addr_info", []):
        if info.get("family") == "inet" and info.get("local") == str(own):
            net = IPv4Interface((own, info["prefixlen"])).network
            if host in net and not info.get("tentative") and not info.get("dadfailed"):
                has_addr = True
                break
    if not has_addr:
        return False
    route_rows = json.loads(
        run_cmd("/usr/bin/ip", "-j", "-4", "route", "get", str(host), "from", str(own), "oif", iface)
    )
    if len(route_rows) != 1:
        return False
    r = route_rows[0]
    return r.get("dev") == iface and r.get("dst") == str(host) and not r.get("gateway")


def send_fds_to_socket(sock_path: Path, fds: list[int]) -> None:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.connect(os.fspath(sock_path))
        sock.sendmsg(
            [b"DSFD"],
            [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", fds))],
        )


@contextlib.contextmanager
def unmanaged_station_patch(ldn, ifname: str, room):
    orig_connect = ldn.wlan.Station.connect

    @contextlib.asynccontextmanager
    async def attach(station):
        if station.name() != ifname or not ifname.startswith("dsc"):
            raise RuntimeError("Unexpected temporary station interface")
        for _ in range(30):
            if subprocess.run(
                ["nmcli", "device", "set", ifname, "managed", "no"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=4,
            ).returncode == 0:
                break
            time.sleep(0.06)
        time.sleep(0.25)
        await station.up()
        subprocess.run(["iw", "dev", ifname, "set", "power_save", "off"], timeout=3, check=True)
        freq = str(ldn.wlan.Channels[room.channel])
        scan = subprocess.run(
            ["iw", "dev", ifname, "scan", "freq", freq, "ssid", room.ssid.hex()],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        rssi = None
        for bss in scan.stdout.split(b"BSS "):
            if bss.lower().startswith(str(room.address).lower().encode()):
                m = re.search(rb"signal: (-?[0-9.]+) dBm", bss)
                if m:
                    rssi = float(m[1].decode())
                break
        log("INFO", "deckshare::wifi::ldn", "Associating with host", channel=room.channel, rssi_dbm=rssi)
        async with orig_connect(station):
            link = run_cmd("iw", "dev", ifname, "link")
            if not link.lower().startswith("connected to " + str(room.address).lower()):
                raise RuntimeError("Failed to confirm associated BSSID")
            log("INFO", "deckshare::wifi::ldn", "Wi-Fi association confirmed", interface=ifname)
            yield

    ldn.wlan.Station.connect = attach
    try:
        yield
    finally:
        ldn.wlan.Station.connect = orig_connect


async def discover_rooms(ldn, trio, keys, phy: str, monitor: str, req: dict):
    ch_filter = req.get("channel")
    all_channels = [ch_filter] if ch_filter is not None else available_ldn_channels(ldn, phy)
    if not all_channels:
        raise RuntimeError("No enabled LDN channels on selected radio")

    # Fast 2-stage scan: probe primary non-DFS GameShare/LDN channels first (~9s)
    # before sweeping remaining channels so Switch 2 hosts are found rapidly.
    if ch_filter is not None:
        stages = [(all_channels, 1.8)]
    else:
        priority = [ch for ch in (36, 40, 44, 48, 149, 153, 157, 161, 1, 6, 11) if ch in all_channels]
        rest = [ch for ch in all_channels if ch not in priority]
        stages = []
        if priority:
            stages.append((priority, 0.85))
        if rest:
            stages.append((rest, 0.75))

    expected_game = (req.get("game_id") or "").upper() or None
    cap_filter = req.get("capacity")
    matches = []
    for channels, dwell in stages:
        log("INFO", "deckshare::wifi::ldn", "Scanning LDN channels", channels=channels)
        with trio.fail_after(8 + len(channels) * dwell):
            rooms = await ldn.scan(
                keys, ifname=monitor, phyname=phy, channels=channels, dwell_time=dwell, protocols=[3]
            )
        for room in rooms:
            if room.security_mode != ldn.SECURITY_MODE_PROD:
                continue
            if not is_eligible_room(room, ch_filter, cap_filter):
                continue
            meta = decode_matching_info(room.application_data)
            if meta is None:
                continue
            if expected_game and meta["app_id"] != expected_game:
                continue
            idx = len(matches) + 1
            info = {
                "index": idx,
                "app_id": meta["app_id"],
                "title": CATALOG.get(meta["app_id"], f"Unknown ({meta['app_id']})"),
                "channel": room.channel,
                "players": room.num_participants,
                "capacity": room.max_participants,
                "control_port": meta["control_port"],
                "rssi_dbm": None,
                "width": meta["width"],
                "height": meta["height"],
                "fps": meta["fps"],
                "host_ref": meta["host_ref"].hex(),
                "variant": meta["variant"],
            }
            matches.append((room, meta, info))
            emit("room", **info)
        if matches:
            break
    return matches


async def run_request(req: dict, invoking_uid: int) -> int:
    cmd = req["cmd"]
    iface = req["interface"]
    allow_no_eth = bool(req.get("allow_no_ethernet", False))
    keys_path = Path(req["keys_path"])
    ldn, trio, keys = load_ldn_runtime(keys_path, invoking_uid)

    phy = (SYS_NET / iface / "phy80211").resolve(strict=True).name
    pid = os.getpid()
    mon_name = f"dsm{pid}"
    sta_name = f"dsc{pid}"

    with radio_guard(phy, (mon_name, sta_name), iface, allow_no_eth):
        if cmd == "scan":
            windows = int(req.get("windows", 1))
            for _ in range(windows):
                matches = await discover_rooms(ldn, trio, keys, phy, mon_name, req)
                if not req.get("watch"):
                    return 0 if matches else 2
                await trio.sleep(1.0)
            return 0

        if cmd == "connect":
            matches = await discover_rooms(ldn, trio, keys, phy, mon_name, req)
            if not matches:
                log("WARN", "deckshare::wifi::ldn", "No matching open GameShare room found")
                return 2
            if len(matches) == 1:
                selected = matches[0]
            else:
                emit("select-prompt", rooms=[m[2] for m in matches])
                ready, _, _ = select.select([sys.stdin], [], [], 30)
                if not ready:
                    log("WARN", "deckshare::wifi::ldn", "Room selection timed out")
                    return 2
                line = sys.stdin.readline().strip()
                choice = json.loads(line).get("select")
                if not isinstance(choice, int) or not 1 <= choice <= len(matches):
                    log("WARN", "deckshare::wifi::ldn", "Room selection cancelled")
                    return 2
                selected = matches[choice - 1]

            room, meta, info = selected
            password = None
            if not req.get("standard_ldn"):
                pp_path = req.get("passphrase_path")
                if not pp_path:
                    raise RuntimeError("Missing passphrase path for LDN connection")
                password = check_owner_private_file(Path(pp_path), invoking_uid, 16, 64)

            params = dict(name=b"lrp:client", app_version=room.app_version)
            if password is not None:
                params["password"] = password
            conn_param = ldn.ConnectNetworkParam(
                network=room, ifname=sta_name, phyname=phy, keys=keys, **params
            )
            conn_param.check()

            with unmanaged_station_patch(ldn, sta_name, room), trio.fail_after(20) as scope:
                async with ldn.connect(conn_param) as station:
                    scope.deadline = float("inf")
                    local_ip = str(IPv4Address(station.participant().ip_address))
                    host_ip = str(IPv4Address(station.info().participants[0].ip_address))
                    if not verify_kernel_link(sta_name, local_ip, host_ip):
                        raise RuntimeError("Kernel address/route verification failed on temporary station")
                    log(
                        "INFO",
                        "deckshare::wifi::ldn",
                        "LDN authenticated and kernel link verified",
                        temporary_iface=sta_name,
                    )

                    if req.get("connect_only"):
                        tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP)
                        try:
                            tcp.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, sta_name.encode() + b"\0")
                            tcp.settimeout(5)
                            tcp.bind((local_ip, 0))
                            tcp.connect((host_ip, meta["control_port"]))
                            log("INFO", "deckshare::wifi::ldn", "Host LRP TCP endpoint verified")
                        finally:
                            tcp.close()
                        return 0

                    fd_sock = req.get("fd_socket")
                    if not fd_sock:
                        raise RuntimeError("Missing fd_socket for live handoff")

                    sockets = []
                    try:
                        tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP)
                        tcp.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, sta_name.encode() + b"\0")
                        tcp.settimeout(5)
                        tcp.bind((local_ip, 0))
                        tcp.connect((host_ip, meta["control_port"]))
                        sockets.append(tcp)
                        for port in (51000, 51001, 51002):
                            udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                            udp.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, sta_name.encode() + b"\0")
                            udp.bind((local_ip, port))
                            sockets.append(udp)

                        send_fds_to_socket(Path(fd_sock), [s.fileno() for s in sockets])
                        emit(
                            "sockets-ready",
                            local_ip=local_ip,
                            host_ip=host_ip,
                            control_port=meta["control_port"],
                            game_id=meta["app_id"],
                            channel=room.channel,
                            temporary_iface=sta_name,
                            host_ref=meta["host_ref"].hex(),
                            variant=meta["variant"],
                        )
                    finally:
                        for s in sockets:
                            s.close()

                    # Keep the LDN station alive until stdin closes (parent exits) or host disconnects.
                    last_count = station.info().num_participants
                    while True:
                        if select.select([sys.stdin], [], [], 0.25)[0]:
                            chunk = sys.stdin.readline()
                            if not chunk:
                                break
                        live = station.info()
                        if live.num_participants != last_count:
                            emit("members-changed", previous=last_count, current=live.num_participants)
                            last_count = live.num_participants
                        await trio.sleep(0.05)
            return 0

        if cmd == "preview":
            # Preview uses the same verified LDN admission + TCP socket handoff model;
            # full LRP decoding & JPEG validation happen in unprivileged Rust (`deckshare-media`).
            log("INFO", "deckshare::wifi::ldn", "Preview scan starting", interface=iface)
            matches = await discover_rooms(ldn, trio, keys, phy, mon_name, req)
            if not matches:
                return 2
            return 0

        raise RuntimeError(f"Unsupported helper command: {cmd}")


def main() -> int:
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, signal.default_int_handler)

    line = sys.stdin.readline()
    if not line:
        emit("error", stage="backend", message="empty stdin request")
        emit("done", code=1)
        return 1
    req = json.loads(line)
    uid = int(os.environ.get("DECKSHARE_INVOKING_UID") or "0")

    try:
        add_vendor_paths()
        import trio
        code = trio.run(run_request, req, uid)
    except KeyboardInterrupt:
        code = 130
    except Exception as exc:
        emit("error", stage=type(exc).__name__, message=str(exc))
        code = 3
    emit("done", code=code)
    return code


if __name__ == "__main__":
    sys.exit(main())
