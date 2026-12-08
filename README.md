# Sidestep-GT

A self-contained Windows application in Rust (`WinTUN` Traffic-Only + `winws` DPI bypass) built to get **Valorant (including Riot Client, store, and friends list)**, game stores (Steam, Epic, GOG), and **qBittorrent** working past campus firewalls.

---

## Quick Download (For Friends)

* **Pre-configured Portable Bundle (Recommended for KIIT Campus Wi-Fi):**
  [Download `Sidestep-GT-KIIT-Portable.zip`](https://github.com/Srihari-Dev-Crypt/SideStep-gt/raw/main/dist/Sidestep-GT-KIIT-Portable.zip)
* **Standalone Executable:**
  [Download `sidestep-gt.exe`](https://github.com/Srihari-Dev-Crypt/SideStep-gt/raw/main/dist/sidestep-gt.exe)

### Setup Steps
1. Extract `Sidestep-GT-KIIT-Portable.zip` into a folder (e.g., `C:\Sidestep-GT\`) and double-click `sidestep-gt.exe`.
2. If **Windows SmartScreen** appears, click **More info -> Run anyway**, then click **Yes** on the Administrator UAC prompt.
   *(If Windows Defender flags `winws.exe` or `WinDivert64.sys`, add an exclusion for the extracted folder or `%LOCALAPPDATA%\SidestepGT\bin`).*
3. Sidestep-GT opens **Disconnected** so you control when it connects. Confirm **Mode** is `Direct DPI Only (winws)` on KIIT campus Wi-Fi, then click **Connect** and wait ~2–3 seconds until it shows **Connected** (`+ DNS Shield` if campus UDP DNS is degraded).
   *(If you downloaded `sidestep-gt.exe` standalone instead of the portable zip, switch **Mode** on the Home screen from `Auto` to `Direct DPI Only (winws)` on campus Wi-Fi before clicking **Connect**.)*
4. Open **Riot Client -> Valorant** (or **qBittorrent**; optionally use **Settings -> Optimize qBittorrent Settings** while qBittorrent is closed).

### Updating to the Latest Version
1. Right-click the **Sidestep-GT** icon in the Windows system tray -> click **Exit** (so Windows unlocks `sidestep-gt.exe` and restores DHCP DNS cleanly).
2. Download the latest [`Sidestep-GT-KIIT-Portable.zip`](https://github.com/Srihari-Dev-Crypt/SideStep-gt/raw/main/dist/Sidestep-GT-KIIT-Portable.zip) (or [`sidestep-gt.exe`](https://github.com/Srihari-Dev-Crypt/SideStep-gt/raw/main/dist/sidestep-gt.exe)).
3. Replace your old `sidestep-gt.exe` in your folder (keep your existing `config.toml` if you want to keep your mode/relays/cache) and launch the new `sidestep-gt.exe`.

---

## Architecture

1. **Cloudflare WARP-Style Dark UI + System Tray (`src/ui.rs`, `src/tray.rs`):**
   - Double-buffered native Win32/GDI+ interface (`Home`, `Connectivity`, `Game Boost`, `Settings`, `About`).
   - Starts **Disconnected** by default (unless `--autoconnect` is passed), with instant tuning cancellation via **Stop Tuning**.
   - Closing the window hides it to the system tray; right-click the tray icon for quick controls or exit.
2. **Local TCP-53 DNS Shield (`src/dns_relay.rs`):**
   - Automatically checks active Wi-Fi UDP DNS health on connect; when campus DNS times out or drops UDP port 53 (preventing `VAL 29` / `ConfigGetFail`), starts an in-process UDP+TCP DNS relay on `127.0.53.1:53` that races TCP port 53 (`1.1.1.1:53`, `8.8.8.8:53`, `9.9.9.9:53`) with TTL caching and cleanly restores your original DHCP/static DNS on disconnect or exit.
2. **3-Tier Auto-Tuning Transport Ladder (`src/tuner.rs`, `src/engine/`):**
   - **Tier 1 (`usque.exe` + `wintun.dll`):** Cloudflare WARP MASQUE over HTTP/3 QUIC or HTTP/2 TCP 443 (`Traffic Only`, preserves Windows DNS).
   - **Tier 2 (`sing-box.exe` + `wintun.dll`):** Custom `vless://` (Reality/TLS), `trojan://`, `hy2://`, `ss://` `"Traffic Only"` TUN (`dns_mode: "disabled"`), with optional **Game Boost** process isolation and USB-tether split routing.
   - **Tier 3 (`winws.exe` + `WinDivert64.sys`):** `Direct DPI Only` mode with TTL `1–12` auto-tuning across TCP (`80, 443, 2053, 2083, 2087, 2096, 2099, 5222, 5223, 6969, 1337, 8080, 8393-8400, 8443`) and UDP (`443, 3478, 19302, 6881, 6969, 50000-50100`).
3. **Game Boost (`src/net_tweaks.rs`, `src/probe/latency.rs`):**
   - Burst STUN ping/jitter/packet-loss telemetry and **Benchmark Best Route** comparison table.
   - Reversible Windows gaming tweaks (`TCPNoDelay`, `TcpAckFrequency`, `NetworkThrottlingIndex`, `SystemResponsiveness`, QoS DSCP 46 for `VALORANT-Win64-Shipping.exe`) with one-click backup/restore.

---

## Build From Source

```powershell
# 1. Fetch pinned vendor binaries into ./vendor
powershell -ExecutionPolicy Bypass -File .\scripts\fetch-vendor.ps1

# 2. Run tests and build self-contained release binary
cargo test --offline
cargo build --release --offline
```
