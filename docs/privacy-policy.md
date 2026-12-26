# Uplook Privacy Policy (Draft)

*Draft for publication at `https://etherealpulse.net/uplook/privacy`. Review and adjust the contact email before publishing.*

**Effective Date:** December 26, 2026
**App:** Uplook (listed on the Mac App Store as "Uplook Monitor")
**Developer:** Ethereal Pulse (`etherealpulse.net`)
**Contact:** `privacy@etherealpulse.net`

> **Not affiliated with SpaceX or Starlink.** Uplook is an independent desktop utility for monitoring Starlink equipment you already own and control.

---

## 1. Summary

- **No developer servers, no analytics, no ads, no tracking.** Uplook does not collect, sell, share, or transmit any personal data, usage metrics, or telemetry to Ethereal Pulse or any third party.
- **Direct connection to Starlink only.** When you sign in, Uplook communicates directly between your Mac and Starlink's servers using your own Starlink account session.
- **Local storage only.** Your history, network rules, device names, alert preferences, and cached settings stay strictly on your Mac inside Uplook's sandboxed App Group container.
- **Encryption on disk.** **Only your Starlink login session is encrypted** (stored in Apple's Data Protection Keychain). Your recorded history database, rules, device names, and cached settings are stored unencrypted as ordinary files inside Uplook's private app folder, protected by macOS file permissions and App Sandbox isolation (and FileVault if enabled on your Mac).

## 2. Information Uplook Processes Locally

When you sign in to your Starlink account, Uplook retrieves information from Starlink to display it to you and keep your local history:

- Dish status, latency, throughput, power draw, alignment, obstruction map, outage events, and firmware/config settings.
- Service plan name, billing cycle dates, and daily data usage totals.
- Router status, firmware version, country code, mesh node names/trust status, custom DNS servers, and connected device names, MAC/IP addresses, signal levels, and byte counters.
- Your Mac's current local network interface IP and MAC addresses (read via `getifaddrs` strictly to avoid pausing this Mac with a network rule).

This information stays on your Mac and is never sent anywhere other than back to your own Starlink account/equipment when you explicitly request a change or run a rule you created.

## 3. Sign-In & Credentials

- Uplook opens a non-persistent `WKWebView` pointing directly to `https://www.starlink.com/auth/login` so you sign in directly with Starlink.
- Uplook never sees or stores your Starlink password.
- Once signed in, the resulting session cookies are stored **only** in Apple's Data Protection Keychain, accessible exclusively to Uplook and its embedded background helper (`Uplook Recorder`) via a shared keychain access group.
- Signing out immediately removes the session from the keychain and stops background recording.

## 4. Background Recorder & Notifications

- The optional background helper (`Uplook Recorder`) is **off by default** and runs only after you turn it on.
- When enabled, it reads your dish and router through your Starlink account every 5 minutes (and checks local rules) and stores results locally in the same App Group folder.
- System notifications are sent locally by `Uplook Recorder` via macOS `UNUserNotificationCenter` only after you grant permission. No remote push servers are used.

## 5. Importing Existing Data

If you choose to import data from an older non-App-Store copy of Uplook, Uplook copies only the selected local data files (history, rules, device names, alert settings, pending reboot records, and cached dish/router settings) from the folder you select via the macOS file picker. Your Starlink login is not imported, lock files are skipped, and your original folder is never modified.

## 6. Debug Data Export

Uplook includes a "Copy debug data" tool that previews a redacted JSON summary before copying anything to your clipboard. It uses a strict allowlist of fields and omits your login, account details, address, GPS coordinates, device IDs, serial numbers, MAC/IP addresses, Wi-Fi names, passwords, and custom device names. Nothing is sent automatically.

## 7. Demo Mode

In demo mode, Uplook uses bundled sample data and makes zero network connections.

## 8. Deleting Your Data

You can remove your saved Starlink login at any time by choosing **Sign out** in Settings. You can delete all local history, rules, and preferences by removing Uplook and clearing its App Group folder (`~/Library/Group Containers/group.net.etherealpulse.uplook.shared/uplook`).

## 9. Children's Privacy

Uplook does not knowingly collect personal information from anyone, including children under 13.

## 10. Changes to This Policy

If this policy changes, the updated version and effective date will be posted at `https://etherealpulse.net/uplook/privacy`.

## 11. Contact

Questions about this privacy policy can be sent to `privacy@etherealpulse.net`.
