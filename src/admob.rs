//! Google sign-in and the AdMob reporting API, using only what Windows already ships
//! (WinHTTP for HTTPS, DPAPI for the saved token, BCrypt for PKCE).

use std::{
    ffi::c_void,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Globalization::{ucal_close, ucal_get, ucal_open, UCAL_DATE, UCAL_GREGORIAN, UCAL_MONTH, UCAL_YEAR},
    Networking::WinHttp::*,
    Security::Cryptography::{
        BCryptGenRandom, BCryptHash, CryptProtectData, CryptUnprotectData, BCRYPT_SHA256_ALG_HANDLE,
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, CRYPT_INTEGER_BLOB,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

const SCOPE: &str = "https://www.googleapis.com/auth/admob.report";
const TOKEN_FILE: &str = "token.bin";

pub enum Error {
    NoClientFile,
    SignedOut,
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
    pub yesterday: String,
    pub this_month: String,
    pub last_month: String,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Folder holding the .exe; the client file and saved token live here.
fn app_dir() -> Result<PathBuf, Error> {
    let exe = std::env::current_exe()?;
    Ok(exe.parent().ok_or("no parent folder for the exe")?.to_path_buf())
}

struct Client {
    id: String,
    secret: String,
}

fn client() -> Result<Client, Error> {
    let path = fs::read_dir(app_dir()?)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with("client_secret") && name.ends_with(".json")
        })
        .ok_or(Error::NoClientFile)?;
    let v: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    let get = |key: &str| {
        v["installed"][key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Other("client_secret file is not a \"Desktop app\" OAuth client".into()))
    };
    Ok(Client { id: get("client_id")?, secret: get("client_secret")? })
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

fn https(method: &str, host: &str, path: &str, headers: &str, body: &[u8]) -> Result<(u32, String), Error> {
    unsafe {
        let session = check(
            WinHttpOpen(
                wide("admob-desktop-widget").as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            ),
            "open",
        )?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000);
        let connection = check(
            WinHttpConnect(session.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0),
            "connect",
        )?;
        let request = check(
            WinHttpOpenRequest(
                connection.0,
                wide(method).as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ),
            "request",
        )?;
        let headers = wide(headers);
        if WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            u32::MAX, // headers are null-terminated
            body.as_ptr().cast(),
            body.len() as u32,
            body.len() as u32,
            0,
        ) == 0
        {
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
        Ok((status, String::from_utf8_lossy(&out).into_owned()))
    }
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(value)) => {
                out.push(value);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn token_request(fields: &[(&str, &str)]) -> Result<Value, Error> {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let (status, text) = https(
        "POST",
        "oauth2.googleapis.com",
        "/token",
        "Content-Type: application/x-www-form-urlencoded",
        body.as_bytes(),
    )?;
    let v: Value = serde_json::from_str(&text)?;
    if status == 200 {
        Ok(v)
    } else if v["error"] == "invalid_grant" {
        Err(Error::SignedOut)
    } else {
        Err(Error::Other(format!(
            "Google sign-in failed ({status}): {} {}",
            v["error"].as_str().unwrap_or(""),
            v["error_description"].as_str().unwrap_or("")
        )))
    }
}

fn api(method: &str, path: &str, access_token: &str, body: Option<Value>) -> Result<Value, Error> {
    let headers = format!("Authorization: Bearer {access_token}\r\nContent-Type: application/json");
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let (status, text) = https(method, "admob.googleapis.com", path, &headers, body.as_bytes())?;
    let v: Value = serde_json::from_str(&text)?;
    if status == 200 {
        return Ok(v);
    }
    // Errors arrive as an object, or as a one-element array from the streaming report.
    let message = v["error"]["message"]
        .as_str()
        .or_else(|| v[0]["error"]["message"].as_str())
        .unwrap_or("unknown error");
    Err(Error::Other(format!("AdMob API error ({status}): {message}")))
}

// ---------------------------------------------------------------- token storage (DPAPI)

fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>, Error> {
    unsafe {
        let source = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = if protect {
            CryptProtectData(&source, null(), null(), null(), null(), 0, &mut output)
        } else {
            CryptUnprotectData(&source, null_mut(), null(), null(), null(), 0, &mut output)
        };
        if ok == 0 {
            return Err(Error::Other("Windows could not protect/unprotect the saved token".into()));
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

fn save_refresh_token(token: &str) -> Result<(), Error> {
    fs::write(app_dir()?.join(TOKEN_FILE), dpapi(token.as_bytes(), true)?)?;
    Ok(())
}

fn load_refresh_token() -> Result<String, Error> {
    let data = fs::read(app_dir()?.join(TOKEN_FILE)).map_err(|_| Error::SignedOut)?;
    let plain = dpapi(&data, false).map_err(|_| Error::SignedOut)?;
    String::from_utf8(plain).map_err(|_| Error::SignedOut)
}

pub fn sign_out() {
    if let Ok(dir) = app_dir() {
        let _ = fs::remove_file(dir.join(TOKEN_FILE));
    }
}

// ---------------------------------------------------------------- browser sign-in (loopback + PKCE)

fn base64url(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            n |= (*b as u32) << (16 - 8 * i);
        }
        for i in 0..=chunk.len() {
            out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn random_string() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    let status = unsafe {
        BCryptGenRandom(null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status != 0 {
        return Err(Error::Other("could not generate random bytes".into()));
    }
    Ok(base64url(&bytes))
}

fn sha256(data: &[u8]) -> Result<[u8; 32], Error> {
    let mut hash = [0u8; 32];
    let status = unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, hash.as_mut_ptr(), 32)
    };
    if status != 0 {
        return Err(Error::Other("SHA-256 failed".into()));
    }
    Ok(hash)
}

/// Reads one browser request; returns the query parameters of the redirect, if it is one.
fn read_redirect(stream: &mut TcpStream) -> Option<Vec<(String, String)>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    while !request.windows(2).any(|w| w == b"\r\n") && request.len() < 16_384 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => request.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&request);
    let query = text.lines().next()?.split_whitespace().nth(1)?.split_once('?')?.1;
    Some(
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (k.to_owned(), percent_decode(v)))
            .collect(),
    )
}

/// Opens the default browser for Google consent and saves the refresh token.
pub fn sign_in() -> Result<(), Error> {
    let client = client()?;
    let verifier = random_string()?;
    let challenge = base64url(&sha256(verifier.as_bytes())?);
    let state = random_string()?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&access_type=offline&prompt=consent\
         &client_id={}&redirect_uri={}&scope={}&state={state}&code_challenge={challenge}&code_challenge_method=S256",
        percent_encode(&client.id),
        percent_encode(&redirect),
        percent_encode(SCOPE),
    );
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(&url).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }

    let deadline = Instant::now() + Duration::from_secs(300);
    let code = loop {
        if Instant::now() > deadline {
            return Err(Error::Other("Sign-in timed out. Click the widget to try again.".into()));
        }
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let Some(params) = read_redirect(&mut stream) else { continue };
        let find = |key: &str| params.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        if find("state").as_deref() != Some(state.as_str()) {
            continue;
        }
        let code = find("code");
        let message = if code.is_some() {
            "Signed in. You can close this tab."
        } else {
            "Sign-in was cancelled. You can close this tab."
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
            message.len()
        );
        break code.ok_or_else(|| Error::Other("Sign-in was cancelled.".into()))?;
    };

    let tokens = token_request(&[
        ("client_id", &client.id),
        ("client_secret", &client.secret),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
        ("grant_type", "authorization_code"),
    ])?;
    let refresh = tokens["refresh_token"].as_str().ok_or("Google did not return a refresh token")?;
    save_refresh_token(refresh)
}

// ---------------------------------------------------------------- report

#[derive(Clone, Copy, Debug, PartialEq)]
struct Date {
    year: i32,
    month: i32,
    day: i32,
}

impl Date {
    fn key(self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }

    fn previous_month(self) -> Date {
        if self.month == 1 {
            Date { year: self.year - 1, month: 12, day: 1 }
        } else {
            Date { year: self.year, month: self.month - 1, day: 1 }
        }
    }

    fn yesterday(self) -> Date {
        if self.day > 1 {
            return Date { day: self.day - 1, ..self };
        }
        let prev = self.previous_month();
        let leap = prev.year % 4 == 0 && (prev.year % 100 != 0 || prev.year % 400 == 0);
        let day = match prev.month {
            2 => 28 + leap as i32,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        Date { day, ..prev }
    }

    fn to_json(self) -> Value {
        json!({ "year": self.year, "month": self.month, "day": self.day })
    }
}

/// Today's date in the AdMob account's reporting time zone (e.g. "America/Los_Angeles").
fn today_in(zone: &str) -> Result<Date, Error> {
    let zone = wide(zone);
    unsafe {
        let mut status = 0; // U_ZERO_ERROR; positive values are failures
        let calendar = ucal_open(zone.as_ptr(), -1, null(), UCAL_GREGORIAN, &mut status);
        if status > 0 || calendar.is_null() {
            return Err(Error::Other("could not read the account time zone".into()));
        }
        let date = Date {
            year: ucal_get(calendar as *const _, UCAL_YEAR, &mut status),
            month: ucal_get(calendar as *const _, UCAL_MONTH, &mut status) + 1,
            day: ucal_get(calendar as *const _, UCAL_DATE, &mut status),
        };
        ucal_close(calendar);
        if status > 0 {
            return Err(Error::Other("could not read today's date".into()));
        }
        Ok(date)
    }
}

/// Adds up daily rows (amounts are in millionths of the currency unit) into the four totals.
fn totals(report: &Value, today: Date) -> Result<[i64; 4], Error> {
    let rows = report.as_array().ok_or("unexpected report format")?;
    let yesterday = today.yesterday().key();
    let this_month = today.key()[..6].to_owned();
    let last_month = today.previous_month().key()[..6].to_owned();
    let today = today.key();

    let mut sums = [0i64; 4];
    for row in rows.iter().map(|item| &item["row"]).filter(|row| !row.is_null()) {
        let date = row["dimensionValues"]["DATE"]["value"].as_str().ok_or("report row without a date")?;
        // int64 values are JSON strings; a zero is omitted entirely.
        let micros = match row["metricValues"]["ESTIMATED_EARNINGS"]["microsValue"].as_str() {
            Some(text) => text.parse::<i64>()?,
            None => 0,
        };
        if date == today {
            sums[0] += micros;
        }
        if date == yesterday {
            sums[1] += micros;
        }
        if date.starts_with(&this_month) {
            sums[2] += micros;
        }
        if date.starts_with(&last_month) {
            sums[3] += micros;
        }
    }
    Ok(sums)
}

fn money(micros: i64, currency: &str) -> String {
    let cents = (micros + 5_000) / 10_000;
    let symbol = if currency == "USD" { "US$".to_owned() } else { format!("{currency} ") };
    format!("{symbol}{}.{:02}", cents / 100, cents % 100)
}

pub fn fetch() -> Result<Earnings, Error> {
    let client = client()?;
    let refresh = load_refresh_token()?;
    let tokens = token_request(&[
        ("client_id", &client.id),
        ("client_secret", &client.secret),
        ("refresh_token", &refresh),
        ("grant_type", "refresh_token"),
    ])
    .inspect_err(|e| {
        if matches!(e, Error::SignedOut) {
            sign_out();
        }
    })?;
    let access = tokens["access_token"].as_str().ok_or("Google did not return an access token")?;

    let accounts = api("GET", "/v1/accounts", access, None)?;
    let account = &accounts["account"][0];
    let name = account["name"].as_str().ok_or("this Google login has no AdMob account")?;
    let currency = account["currencyCode"].as_str().unwrap_or("USD");
    let today = today_in(account["reportingTimeZone"].as_str().unwrap_or("America/Los_Angeles"))?;

    let report = api(
        "POST",
        &format!("/v1/{name}/networkReport:generate"),
        access,
        Some(json!({ "reportSpec": {
            "dateRange": { "startDate": today.previous_month().to_json(), "endDate": today.to_json() },
            "dimensions": ["DATE"],
            "metrics": ["ESTIMATED_EARNINGS"]
        }})),
    )?;
    let [a, b, c, d] = totals(&report, today)?;
    Ok(Earnings {
        today: money(a, currency),
        yesterday: money(b, currency),
        this_month: money(c, currency),
        last_month: money(d, currency),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: i32, day: i32) -> Date {
        Date { year, month, day }
    }

    fn row(day: &str, micros: &str) -> Value {
        json!({ "row": {
            "dimensionValues": { "DATE": { "value": day } },
            "metricValues": { "ESTIMATED_EARNINGS": { "microsValue": micros } }
        }})
    }

    #[test]
    fn month_and_year_boundaries() {
        assert_eq!(date(2027, 1, 1).yesterday(), date(2026, 12, 31));
        assert_eq!(date(2028, 3, 1).yesterday(), date(2028, 2, 29));
        assert_eq!(date(2027, 3, 1).yesterday(), date(2027, 2, 28));
        assert_eq!(date(2027, 1, 15).previous_month(), date(2026, 12, 1));
    }

    #[test]
    fn sums_rows_into_four_totals() {
        let report = json!([
            { "header": {} },
            row("20261130", "850000"),
            row("20261201", "1000000"),
            row("20261212", "2050000"),
            row("20261213", "1040000"),
            { "footer": {} }
        ]);
        let Ok(sums) = totals(&report, date(2026, 12, 13)) else { panic!("parse failed") };
        assert_eq!(sums, [1_040_000, 2_050_000, 4_090_000, 850_000]);
    }

    #[test]
    fn yesterday_counts_toward_last_month_on_the_first() {
        let report = json!([row("20261130", "2000000")]);
        let Ok(sums) = totals(&report, date(2026, 12, 1)) else { panic!("parse failed") };
        assert_eq!(sums, [0, 2_000_000, 0, 2_000_000]);
    }

    #[test]
    fn formats_money() {
        assert_eq!(money(1_040_000, "USD"), "US$1.04");
        assert_eq!(money(13_385_000, "USD"), "US$13.39");
        assert_eq!(money(0, "INR"), "INR 0.00");
    }

    #[test]
    fn pkce_challenge_matches_openssl() {
        let Ok(hash) = sha256(b"dBjftJeZ4CVP-mB92K27uhbUJU1gqUQWKXZElf3IDHE") else { panic!("hash failed") };
        assert_eq!(base64url(&hash), "l-1nIucr_sJL15Ul-OrgnO2rbW0RTt19Wrmkg5Akcwc");
    }

    #[test]
    fn reads_today_from_an_iana_zone() {
        let Ok(today) = today_in("Asia/Kolkata") else { panic!("ICU failed") };
        assert!(today.year >= 2025 && (1..=12).contains(&today.month) && (1..=31).contains(&today.day));
    }

    #[test]
    fn percent_round_trip() {
        assert_eq!(percent_decode(&percent_encode("4/0Ab-c d")), "4/0Ab-c d");
    }
}
