//! Unity Ads earnings from the Unity Monetization Stats API, over WinHTTP (built into Windows).
//!
//! Setup is one small file next to the exe, `unity_config.json`, holding the Organization core ID
//! and a Monetization Stats API key from cloud.unity.com/monetization > Settings > API management.

use std::{
    ffi::c_void,
    fs,
    path::PathBuf,
    ptr::{null, null_mut},
};

use serde_json::Value;
use windows_sys::Win32::{Networking::WinHttp::*, System::SystemInformation::GetSystemTime};

pub const CONFIG_FILE: &str = "unity_config.json";
pub const CONFIG_TEMPLATE: &str = "{\n  \"organization_id\": \"PASTE_ORGANIZATION_CORE_ID_HERE\",\n  \"api_key\": \"PASTE_MONETIZATION_STATS_API_KEY_HERE\"\n}\n";

const HOST: &str = "monetization.api.unity.com";
/// Daily European Central Bank reference rates; no key needed.
const RATE_HOST: &str = "api.frankfurter.dev";
const RATE_PATH: &str = "/v1/latest?base=USD&symbols=INR";
/// Names Unity might use for the day column; the API documentation does not show a response.
const DATE_KEYS: [&str; 5] = ["timestamp", "date", "day", "time", "start_time"];

pub enum Error {
    NoConfig,
    Other(String),
}

impl<T: std::fmt::Display> From<T> for Error {
    fn from(e: T) -> Self {
        Error::Other(e.to_string())
    }
}

#[derive(Clone)]
pub struct Earnings {
    pub today: String,
    pub this_month: String,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn config_path() -> Result<PathBuf, Error> {
    let exe = std::env::current_exe()?;
    Ok(exe.parent().ok_or("no parent folder for the exe")?.join(CONFIG_FILE))
}

struct Config {
    organization_id: String,
    api_key: String,
    /// Optional fixed rupees-per-dollar from the settings file; otherwise the live rate is used.
    usd_to_inr: Option<f64>,
}

fn config() -> Result<Config, Error> {
    let text = fs::read_to_string(config_path()?).map_err(|_| Error::NoConfig)?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("{CONFIG_FILE} is not valid JSON: {e}"))?;
    let get = |key: &str| {
        value[key].as_str().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("PASTE_")).map(str::to_owned)
    };
    let (Some(organization_id), Some(api_key)) = (get("organization_id"), get("api_key")) else {
        return Err(Error::NoConfig);
    };
    if !organization_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(Error::Other(format!("organization_id in {CONFIG_FILE} has unexpected characters")));
    }
    if api_key.contains(['\r', '\n']) {
        return Err(Error::Other(format!("api_key in {CONFIG_FILE} must be on one line")));
    }
    let usd_to_inr = match &value["usd_to_inr"] {
        Value::Null => None,
        other => match number_of(other) {
            rate if rate > 0.0 => Some(rate),
            _ => return Err(Error::Other(format!("usd_to_inr in {CONFIG_FILE} must be a number above 0, or left out"))),
        },
    };
    Ok(Config { organization_id, api_key, usd_to_inr })
}

// ---------------------------------------------------------------- HTTPS

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn check(handle: *mut c_void, what: &str) -> Result<Handle, Error> {
    if handle.is_null() {
        Err(net_error(what))
    } else {
        Ok(Handle(handle))
    }
}

fn net_error(what: &str) -> Error {
    Error::Other(format!("Network error ({what}): {}", std::io::Error::last_os_error()))
}

struct Response {
    status: u32,
    body: String,
    location: Option<String>,
}

/// One GET over HTTPS. Redirects are not followed here, so the caller decides what to send onward.
fn get(host: &str, path: &str, headers: &str) -> Result<Response, Error> {
    unsafe {
        let session = check(
            WinHttpOpen(wide("unity-ads-widget").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0),
            "open",
        )?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 70_000);
        let connection =
            check(WinHttpConnect(session.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0), "connect")?;
        let request = check(
            WinHttpOpenRequest(
                connection.0,
                wide("GET").as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ),
            "request",
        )?;
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&never as *const u32).cast(), 4);
        let headers = wide(headers);
        if WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, null(), 0, 0, 0) == 0 {
            return Err(net_error("send"));
        }
        if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(net_error("receive"));
        }

        let mut status = 0u32;
        let mut size = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut size,
            null_mut(),
        );

        let mut buffer = [0u16; 2048];
        let mut size = (buffer.len() * 2) as u32;
        let location = (WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            null(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
        ) != 0)
            .then(|| String::from_utf16_lossy(&buffer[..size as usize / 2]));

        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read) == 0 {
                return Err(net_error("read"));
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }
        Ok(Response { status, body: String::from_utf8_lossy(&out).into_owned(), location })
    }
}

/// Splits "https://host/path?query" into host and path.
fn split_https(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').map_or((rest, String::from("/")), |(h, p)| (h, format!("/{p}")));
    (!host.is_empty() && !host.contains(['@', ' '])).then(|| (host.to_owned(), path))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Unity may answer with a redirect to the file that holds the data. The API key goes only to
/// Unity's own host; the redirect target (a download address) gets a plain request.
fn download(path: &str, api_key: &str) -> Result<String, Error> {
    let headers = format!("Authorization: Token {api_key}\r\nAccept: application/json");
    let mut response = get(HOST, path, &headers)?;
    for _ in 0..4 {
        let (300..=399, Some(location)) = (response.status, response.location.clone()) else { break };
        let (host, path) = if location.starts_with('/') {
            (HOST.to_owned(), location)
        } else {
            split_https(&location).ok_or("Unity redirected to an address that is not https")?
        };
        // Stay authenticated only while we are still talking to Unity's API host.
        let headers = if host == HOST { headers.as_str() } else { "Accept: application/json" };
        response = get(&host, &path, headers)?;
    }

    match response.status {
        200 => Ok(response.body),
        400 | 401 | 403 => Err(Error::Other(format!(
            "Unity rejected the request ({}). Check organization_id and api_key in {CONFIG_FILE}. {}",
            response.status,
            api_message(&response.body)
        ))),
        404 => Err(Error::Other(format!("Unity could not find that organization. Check organization_id in {CONFIG_FILE}."))),
        429 => Err(Error::Other("Unity says too many requests. The widget will retry.".into())),
        status => Err(Error::Other(format!("Unity API error ({status}). {}", api_message(&response.body)))),
    }
}

/// The `msg` text from an error body like {"errors":[{"msg":"..."}]}, if there is one.
fn api_message(body: &str) -> String {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    value["errors"][0]["msg"].as_str().unwrap_or("").to_owned()
}

/// Rupees per US dollar from the live rate, remembered so a failed lookup can reuse the last one.
fn live_rate() -> Result<f64, Error> {
    static LAST: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);
    let fetched = get(RATE_HOST, RATE_PATH, "Accept: application/json").and_then(|response| match response.status {
        200 => rate_from(&response.body),
        status => Err(Error::Other(format!("rate service answered {status}"))),
    });
    let mut last = LAST.lock().unwrap();
    match fetched {
        Ok(rate) => {
            *last = Some(rate);
            Ok(rate)
        }
        Err(Error::Other(why)) => (*last).ok_or_else(|| Error::Other(format!("Could not get the USD to INR rate ({why}). Set usd_to_inr in {CONFIG_FILE} to use your own."))),
        Err(other) => Err(other),
    }
}

/// The INR rate from {"rates":{"INR":92.31}}.
fn rate_from(body: &str) -> Result<f64, Error> {
    let value: Value = serde_json::from_str(body)?;
    match value["rates"]["INR"].as_f64() {
        Some(rate) if rate > 0.0 && rate.is_finite() => Ok(rate),
        _ => Err(Error::Other("rate service gave no INR rate".into())),
    }
}

// ---------------------------------------------------------------- reading the answer

type Day = String;

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Days since 1970-01-01 to a calendar date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (month <= 2) as i64, month, day)
}

/// "2026-12-17..." (any ISO timestamp) or a Unix time in seconds/milliseconds, as YYYY-MM-DD.
fn day_of(value: &Value) -> Option<Day> {
    match value {
        Value::String(text) => {
            let head = text.get(..10)?;
            let bytes = head.as_bytes();
            let shaped = bytes.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
            shaped.then(|| head.to_owned())
        }
        Value::Number(number) => {
            let seconds = number.as_i64()?;
            let seconds = if seconds > 100_000_000_000 { seconds / 1000 } else { seconds };
            let (y, m, d) = civil_from_days(seconds.div_euclid(86_400));
            Some(format!("{y:04}-{m:02}-{d:02}"))
        }
        _ => None,
    }
}

fn number_of(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// One (day, revenue) pair per row, from a JSON array (bare or wrapped in an object) or CSV.
fn rows(text: &str) -> Result<Vec<(Day, f64)>, Error> {
    let Ok(value) = serde_json::from_str::<Value>(text) else { return csv_rows(text) };
    let list = match &value {
        Value::Array(list) => list,
        Value::Object(map) => map.values().find_map(Value::as_array).ok_or_else(|| unexpected(text))?,
        _ => return Err(unexpected(text)),
    };
    let mut out = Vec::new();
    let mut saw_revenue = list.is_empty();
    for row in list {
        saw_revenue |= !row["revenue_sum"].is_null();
        let Some(day) = DATE_KEYS.iter().find_map(|key| day_of(&row[*key])) else {
            let keys = row.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            return Err(Error::Other(format!("Unity's answer has no date column I recognise (columns: {keys})")));
        };
        out.push((day, number_of(&row["revenue_sum"])));
    }
    if !saw_revenue {
        // Better to say so than to show a convincing US$0.00.
        let keys = list[0].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
        return Err(Error::Other(format!("Unity's answer has no revenue_sum column (columns: {keys})")));
    }
    Ok(out)
}

fn csv_rows(text: &str) -> Result<Vec<(Day, f64)>, Error> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header: Vec<String> = lines.next().ok_or_else(|| unexpected(text))?.split(',').map(|c| c.trim().trim_matches('"').to_lowercase()).collect();
    let date = header.iter().position(|c| DATE_KEYS.contains(&c.as_str())).ok_or_else(|| unexpected(text))?;
    let revenue = header.iter().position(|c| c == "revenue_sum").ok_or_else(|| unexpected(text))?;
    let mut out = Vec::new();
    for line in lines {
        let cells: Vec<&str> = line.split(',').map(|c| c.trim().trim_matches('"')).collect();
        let day = cells.get(date).and_then(|c| day_of(&Value::String((*c).to_owned())));
        if let Some(day) = day {
            out.push((day, cells.get(revenue).and_then(|c| c.parse().ok()).unwrap_or(0.0)));
        }
    }
    Ok(out)
}

fn unexpected(text: &str) -> Error {
    let sample: String = text.chars().take(120).collect();
    Error::Other(format!("Unexpected answer from Unity: {sample}"))
}

/// Adds up revenue for one day and for the month it is in.
fn totals(rows: &[(Day, f64)], today: &str) -> (f64, f64) {
    let month = &today[..7];
    rows.iter().fold((0.0, 0.0), |(day, total), (when, revenue)| {
        (day + if when == today { *revenue } else { 0.0 }, total + if when.starts_with(month) { *revenue } else { 0.0 })
    })
}

/// Rupees in Indian digit grouping: ₹12,34,567.89.
fn rupees(amount: f64) -> String {
    let paise = (amount * 100.0).round() as i64;
    let whole = (paise / 100).to_string();
    let digits: Vec<char> = whole.chars().collect();
    let mut grouped = String::new();
    for (i, digit) in digits.iter().enumerate() {
        let left = digits.len() - i;
        // A comma before the last three digits, then before every two digits.
        if i > 0 && (left == 3 || (left > 3 && (left - 3) % 2 == 0)) {
            grouped.push(',');
        }
        grouped.push(*digit);
    }
    format!("\u{20B9}{grouped}.{:02}", paise % 100)
}

pub fn fetch() -> Result<Earnings, Error> {
    let config = config()?;
    // Unity's days split at 00:00 UTC, so "today" is the UTC date.
    let now = unsafe {
        let mut now = std::mem::zeroed();
        GetSystemTime(&mut now);
        now
    };
    let today = format!("{:04}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay);
    let start = format!("{:04}-{:02}-01T00:00:00Z", now.wYear, now.wMonth);
    let end = format!("{today}T23:59:59Z");

    let path = format!(
        "/stats/v1/operate/organizations/{}?fields=revenue_sum&scale=day&start={}&end={}",
        config.organization_id,
        percent_encode(&start),
        percent_encode(&end)
    );
    let (day, month) = totals(&rows(&download(&path, &config.api_key)?)?, &today);
    // Unity's figures are taken as US dollars; the widget shows rupees.
    let rate = match config.usd_to_inr {
        Some(rate) => rate,
        None => live_rate()?,
    };
    Ok(Earnings { today: rupees(day * rate), this_month: rupees(month * rate) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_bare_json_array_with_iso_timestamps() {
        let text = r#"[{"timestamp":"2026-12-16T00:00:00.000Z","revenue_sum":2.5},{"timestamp":"2026-12-17T00:00:00.000Z","revenue_sum":"0.75"}]"#;
        let Ok(found) = rows(text) else { panic!("parse failed") };
        assert_eq!(found, vec![("2026-12-16".to_owned(), 2.5), ("2026-12-17".to_owned(), 0.75)]);
    }

    #[test]
    fn reads_rows_wrapped_in_an_object_and_epoch_times() {
        let text = r#"{"data":[{"timestamp":1797465600000,"revenue_sum":1.0}]}"#; // 2026-12-17 00:00 UTC
        let Ok(found) = rows(text) else { panic!("parse failed") };
        assert_eq!(found, vec![("2026-12-17".to_owned(), 1.0)]);
    }

    #[test]
    fn reads_csv() {
        let text = "timestamp,revenue_sum\n2026-12-16T00:00:00Z,3.25\n2026-12-17T00:00:00Z,0.5\n";
        let Ok(found) = rows(text) else { panic!("parse failed") };
        assert_eq!(found, vec![("2026-12-16".to_owned(), 3.25), ("2026-12-17".to_owned(), 0.5)]);
    }

    #[test]
    fn missing_revenue_counts_as_zero_and_unknown_columns_are_reported() {
        let Ok(found) = rows(r#"[{"timestamp":"2026-12-16T00:00:00Z","revenue_sum":1},{"timestamp":"2026-12-17T00:00:00Z"}]"#) else {
            panic!("parse failed")
        };
        assert_eq!(found, vec![("2026-12-16".to_owned(), 1.0), ("2026-12-17".to_owned(), 0.0)]);
        let Err(Error::Other(message)) = rows(r#"[{"timestamp":"2026-12-17T00:00:00Z","revenue":4}]"#) else { panic!("should fail") };
        assert!(message.contains("revenue_sum") && message.contains("revenue"));
        assert_eq!(rows("[]").map(|r| r.len()).ok(), Some(0));
        let Err(Error::Other(message)) = rows(r#"[{"when":"x","revenue_sum":1}]"#) else { panic!("should fail") };
        assert!(message.contains("when"));
    }

    #[test]
    fn sums_today_and_this_month() {
        let data = vec![
            ("2026-11-30".to_owned(), 9.0),
            ("2026-12-01".to_owned(), 1.0),
            ("2026-12-16".to_owned(), 2.0),
            ("2026-12-17".to_owned(), 0.5),
        ];
        assert_eq!(totals(&data, "2026-12-17"), (0.5, 3.5));
    }

    #[test]
    fn formats_rupees_with_indian_grouping() {
        assert_eq!(rupees(0.0), "\u{20B9}0.00");
        assert_eq!(rupees(1.04), "\u{20B9}1.04");
        assert_eq!(rupees(999.0), "\u{20B9}999.00");
        assert_eq!(rupees(1000.0), "\u{20B9}1,000.00");
        assert_eq!(rupees(12345.67), "\u{20B9}12,345.67");
        assert_eq!(rupees(123456.0), "\u{20B9}1,23,456.00");
        assert_eq!(rupees(1234567.891), "\u{20B9}12,34,567.89");
        assert_eq!(rupees(12345678.0), "\u{20B9}1,23,45,678.00");
    }

    #[test]
    fn reads_the_rate() {
        assert_eq!(rate_from(r#"{"amount":1.0,"base":"USD","rates":{"INR":92.31}}"#).ok(), Some(92.31));
        assert!(rate_from(r#"{"rates":{}}"#).is_err());
        assert!(rate_from(r#"{"rates":{"INR":0}}"#).is_err());
        assert!(rate_from("not json").is_err());
    }

    #[test]
    fn splits_redirect_addresses() {
        assert_eq!(split_https("https://files.example.com/a/b?x=1"), Some(("files.example.com".into(), "/a/b?x=1".into())));
        assert_eq!(split_https("http://insecure.example.com/"), None);
    }

    #[test]
    fn epoch_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_804), (2026, 12, 17));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Needs internet. Sends made-up credentials, so nothing about any real account is involved.
    #[test]
    #[ignore]
    fn the_live_rate_is_sensible() {
        let Ok(rate) = live_rate() else { panic!("no rate") };
        println!("1 USD = {rate} INR");
        assert!((30.0..300.0).contains(&rate));
    }

    #[test]
    #[ignore]
    fn unity_answers_a_bad_key_with_a_clear_error() {
        let path = "/stats/v1/operate/organizations/not-a-real-org?fields=revenue_sum&scale=day&start=2026-12-01T00%3A00%3A00Z&end=2026-12-17T23%3A59%3A59Z";
        let Err(Error::Other(message)) = download(path, "not-a-real-key") else { panic!("expected an error") };
        println!("Unity said: {message}");
        assert!(message.contains("rejected") || message.contains("could not find"), "{message}");
    }
}
