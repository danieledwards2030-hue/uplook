# Uplook Privacy Policy

**Effective Date:** December 30, 2026
**App:** Uplook (listed on the Mac App Store as "Uplook Monitor")
**Developer:** Ethereal Pulse (`etherealpulse.net`)
**Contact:** `privacy@etherealpulse.net`

> **Not affiliated with SpaceX or Starlink.** Uplook is an independent desktop utility for monitoring Starlink equipment you already own and control.

---

## 1. Summary

- **No developer servers, no analytics, no ads, no tracking.** Uplook does not collect, sell, share, or transmit any personal data, usage metrics, or telemetry to Ethereal Pulse or any third party.
- **Direct connection to Starlink (and CelesTrak for Satellites view).** When you sign in, Uplook communicates directly between your computer and Starlink's servers using your own Starlink account session. Only when you open the **Satellites** view (outside demo mode), Uplook may download the public Starlink orbital catalog from **CelesTrak** (`celestrak.org`) at most once every 6 hours, sending no location, account details, or login cookie.
- **Local storage only.** Your history, network rules, device names, alert preferences (including optional quiet hours), electricity/battery preferences (`energy-prefs.json`), theme preference, optional entered dish locations, cached settings, and cached satellite catalog stay strictly on your computer inside Uplook's private app folder (or App Group container on the Mac App Store build).
- **Encryption on disk.** **Only your Starlink login session is encrypted** (stored in Apple's Data Protection Keychain on Mac App Store builds, or encrypted using your OS keychain on desktop builds). Your recorded history database (including firmware spans, per-device daily usage totals, and rule action logs), rules, device names, optional entered locations, energy/battery settings, alert quiet hours, theme setting, and cached settings are stored unencrypted as ordinary files inside Uplook's private app folder, protected by OS file permissions and App Sandbox isolation on the Mac App Store build (and full-disk encryption if enabled on your computer).

## 2. Information Uplook Processes Locally

When you sign in to your Starlink account, Uplook retrieves information from Starlink to display it to you and keep your local history:

- Dish status, latency, throughput, power draw, alignment, obstruction map, outage events, and firmware/config settings.
- Service plan name, billing cycle dates, and daily data usage totals.
- Approximate dish location from data already returned by Starlink (`H3CellId` area cell from telemetry or the registered service address coordinates on your service line), or an approximate location you type in yourself. This is **hidden until you click "Show location"**, never written to logs or debug data, and never sent to CelesTrak or any map tile service (Uplook bundles its public-domain map locally). Apple Maps (macOS) or OpenStreetMap (Linux/Windows) opens only if you click the external map button.
- Router status, firmware version, country code, WiFi network settings (names, security mode, subnets — WiFi passwords are never saved to disk or logged, and are cleared from memory when you close or finish the form), mesh node names/trust status, custom DNS servers, and connected device names, MAC/IP addresses, signal levels, byte counters, per-device speed history, per-device daily usage totals (kept 35 days), and per-device rule action logs (kept 30 days) recorded every 5 minutes.
- Your computer's current local network interface IP and MAC addresses (read via `getifaddrs` on macOS/Linux or `GetAdaptersAddresses` on Windows strictly to avoid pausing this computer with a network rule).

This information stays on your computer and is never sent anywhere other than back to your own Starlink account/equipment when you explicitly request a change or run a rule you created.

## 2a. Satellites View & CelesTrak

- Only while the **Satellites** view is open (and not in demo mode), Uplook fetches the public Starlink GP CSV list from `https://celestrak.org/NORAD/elements/gp.php?GROUP=starlink&FORMAT=csv` at most once every 6 hours, caches it locally (`satellites-starlink.csv`), and calculates satellite positions on your computer.
- Uplook never sends your dish location, account details, or Starlink session to CelesTrak; like any website request, CelesTrak receives only the standard HTTP request, your network IP address, and Uplook's `User-Agent` string.
- If CelesTrak returns any non-200 response or cannot be reached, Uplook stops asking immediately, waits before trying again (at least 2 hours after a connection failure, 6 hours after a refusal), and continues using the cached copy if one exists.
- The background recorder never contacts CelesTrak.

## 3. Sign-In & Credentials

- On macOS App Store builds, Uplook opens a non-persistent `WKWebView` pointing directly to `https://www.starlink.com/account`; on desktop Linux/Windows/non-store macOS builds, the separate `uplook-signin` helper opens a temporary sign-in window so you sign in directly with Starlink.
- Uplook never sees or stores your Starlink password.
- Once signed in, the resulting session cookies are stored **only** in Apple's Data Protection Keychain (Mac App Store builds, shared exclusively with `Uplook Recorder`) or encrypted locally on disk with XChaCha20-Poly1305 using a key stored in your OS keychain/credential store (direct macOS Keychain, Windows Credential Manager, or Linux Secret Service).
- Signing out immediately removes the saved session and stops background recording.

## 4. Background Recorder & Notifications

- The optional background helper (`Uplook Recorder`) is **off by default** and runs only after you turn it on.
- When enabled, it reads your dish and router through your Starlink account every 5 minutes (and checks local rules), recording dish telemetry, firmware versions, per-device byte counters, per-device daily usage totals, per-device speed samples, and rule action logs locally in `history.db`.
- Any saved dish location (`dish-locations.json`) stays strictly on your device and is never sent to CelesTrak or any third party.
- System notifications are sent locally (`UNUserNotificationCenter` on Mac App Store builds, `osascript` on direct macOS, desktop notifications on Linux, and toast notifications on Windows) only after you enable them (and grant permission on macOS). You can configure local quiet hours in `alerts-prefs.json` to silence non-critical (or all) OS notifications while still logging alerts in the bell and Activity page. No remote push servers are used.

## 5. Importing Existing Data & Local Backup/Restore

- **Importing existing data:** If you choose to import data from an older non-App-Store copy of Uplook, Uplook copies only the selected local data files (history, rules, device names, alert settings, pending reboot records, and cached dish/router settings) from the folder you select via the macOS file picker. Your Starlink login is not imported, lock files are skipped, symlinks are refused, and your original folder is never modified.
- **Local backup & restore:** In Settings → Backup & restore, you can save or restore a private local folder containing an explicit allowlist of Uplook settings JSON files and an optional snapshot of `history.db`. Backups **never** include your Starlink login, lock files, or cached satellite data, and restores require background recording to be turned off and validate file contents before replacing anything.

## 6. History, Health Reports & Debug Data Export

- **History export:** In Settings, you can export your local dish history (daily summary, outages & events, speed tests, or full JSON) to your clipboard or a file you choose (Downloads on Linux/Windows, or the destination selected via the save panel on macOS). Exports never include login cookies, account details, IPs, MACs, or location.
- **Monthly health report:** From Activity or Settings, you can generate and preview a redacted plain-text summary for the last 30 days or any recorded month (availability, outage causes excluding scheduled sleep, latency, speed tests, data, energy/estimated cost, and firmware versions seen). It never includes dish IDs, serial numbers, account IDs, IP/MAC addresses, location, WiFi names, or device names. Nothing is sent anywhere unless you copy or save and share it yourself.
- **Debug data:** Uplook includes a "Copy debug data" tool that previews a redacted JSON summary before copying anything to your clipboard. It uses a strict allowlist of fields and omits your login, account details, address, GPS coordinates, device IDs, serial numbers, MAC/IP addresses, Wi-Fi names, passwords, and custom device names. Nothing is sent automatically.

## 7. Demo Mode & Themes

- In demo mode, Uplook uses bundled sample data (seeded into an isolated temporary folder) and makes zero network connections.
- Your appearance choice (Dark, Light, or System) is saved locally inside Uplook's private app folder.

## 8. Deleting Your Data

You can remove your saved Starlink login at any time by choosing **Sign out** in Settings. You can delete all local history, rules, and preferences by removing Uplook and clearing its app data folder:
- **Mac App Store:** `~/Library/Group Containers/group.net.etherealpulse.uplook.shared/uplook`
- **macOS (direct):** `~/Library/Application Support/uplook`
- **Linux:** `~/.local/share/uplook` (or `$XDG_DATA_HOME/uplook`)
- **Windows:** `%LOCALAPPDATA%\uplook`

## 9. Children's Privacy

Uplook does not knowingly collect personal information from anyone, including children under 13.

## 10. Changes to This Policy

If this policy changes, the updated version and effective date will be posted at `https://etherealpulse.net/uplook/privacy`.

## 11. Contact

Questions about this privacy policy can be sent to `privacy@etherealpulse.net`.
