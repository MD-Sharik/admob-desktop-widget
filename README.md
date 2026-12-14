# AdMob Desktop Widget (Windows / Rust)

A tiny native Win32 widget that sits on the desktop and shows AdMob estimated earnings:
today, yesterday, this month and last month. No Electron, browser or webview.

[Website](https://md-sharik.github.io/admob-desktop-widget/) ·
[Privacy Policy](https://md-sharik.github.io/admob-desktop-widget/privacy.html) ·
[Terms of Service](https://md-sharik.github.io/admob-desktop-widget/terms.html)

## Build

```powershell
cargo build --release
```

The exe is `target\release\admob-desktop-widget.exe`.

## One-time Google setup

The AdMob API only answers to a signed-in Google account, so you need your own (free) OAuth client.

1. Open [Google Cloud Console](https://console.cloud.google.com/) and create or pick a project.
2. **APIs & Services > Library**: enable **AdMob API**.
3. **Google Auth Platform**: set up the consent screen (audience **External**), then under
   **Audience** press **Publish app**. If you leave it in *Testing*, Google signs you out every 7 days.
4. **Google Auth Platform > Clients**: create a client of type **Desktop app** and download its JSON.
5. Put that `client_secret_....json` file in the same folder as the exe (keep its name).
6. Start the widget, right-click it and choose **Sign in with Google**. Use the Google account that
   owns your AdMob. On the "Google hasn't verified this app" page, choose **Advanced** and continue.

Tip: copy the exe and the JSON to a permanent folder (e.g. `C:\Users\<you>\AdMobWidget`) before
signing in, because `cargo clean` empties `target`.

## Using it

- `↻` refreshes now; it also refreshes every 15 minutes (every minute after a failure).
- Right-click: refresh, sign in/out, open AdMob, show last error, **Start with Windows**, exit.
- It stays behind other windows, in the top-right corner of the main screen.

"Today" follows your AdMob account's reporting time zone, so it matches the AdMob dashboard.
Earnings are estimates, as they are on the dashboard.

## Privacy

It requests only the `admob.report` scope and talks only to Google. The refresh token is saved as
`token.bin` next to the exe, encrypted with Windows DPAPI for your user account. Do not share
`client_secret_*.json` or `token.bin`.
