# Unity Ads Desktop Widget (Windows / Rust)

A tiny native Win32 widget that sits on the desktop and shows your Unity Ads revenue in rupees:
today so far and this month so far. No Electron, browser or webview.

[Website](https://md-sharik.github.io/admob-desktop-widget/) ·
[Privacy Policy](https://md-sharik.github.io/admob-desktop-widget/privacy.html) ·
[Terms of Service](https://md-sharik.github.io/admob-desktop-widget/terms.html)

## Build

```powershell
cargo build --release
```

The exe is `target\release\unity-ads-widget.exe`. Copy it to a permanent folder, because `cargo clean`
empties `target`.

## One-time setup

The widget reads your numbers from the Unity Monetization Stats API with an API key.

1. Open [cloud.unity.com/monetization](https://cloud.unity.com/monetization) and sign in.
2. Go to **Monetization > Settings > API management**.
3. Copy your **Organization core ID**, and the key under **Monetization Stats API Access**
   (press **Create Api Key** if there is none).
4. Start the widget and click it (or right-click > **Open settings file**). Notepad opens
   `unity_config.json`. Paste the two values, keeping the quotes, and save:

   ```json
   {
     "organization_id": "your-organization-core-id",
     "api_key": "your-api-key"
   }
   ```

5. Click the refresh button on the widget.

## Using it

- Refreshes every 15 minutes (every minute after a failure); the refresh button does it now.
- The eye button hides or shows the numbers; the choice is remembered.
- Right-click: refresh, hide numbers, open the Unity dashboard, open the settings file, show last
  error, **Start with Windows**, exit.
- A small, nearly transparent block in the top-right corner of the main screen. It stays behind other windows and
  remains visible on **Show desktop** (Win+D or the taskbar corner).

Notes:

- Unity splits its days at **00:00 UTC**, so "today so far" is the UTC day, which can differ from your
  local day.
- Unity's figures are taken as US dollars and converted to rupees (₹) at the daily European Central
  Bank rate from frankfurter.dev, looked up on each refresh. To use a fixed rate instead, add
  `"usd_to_inr": 90.5` (your number) to `unity_config.json`.
- Unity's page for this API does not show an example answer, so the reader accepts JSON or CSV with a
  `timestamp`/`date` column and `revenue_sum`. If the widget says **Failed**, right-click > **Show last
  error** says what Unity sent back.

## Privacy

It talks to Unity, and to frankfurter.dev for the dollar-to-rupee rate (no account or key; it sends
nothing about you). With `usd_to_inr` set it does not contact the rate service at all. Your API key is stored as plain text in `unity_config.json` next to the exe;
anyone who can read that file can read your Unity revenue stats, so do not share it or commit it.
