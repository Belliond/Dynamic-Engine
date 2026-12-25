//! Weather via WinHTTP: ip-api.com geolocation, then open-meteo.com current
//! conditions. 30-minute cache at `%APPDATA%\DynamicEngine\weather.json`. No network
//! call happens unless the widgets module requests a refresh while weather is enabled.

use crate::app::AppCore;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

#[derive(Clone, Debug, PartialEq)]
pub enum WeatherState {
    Disabled,
    Loading,
    Ready { temp_c: f64, city: String, desc: String, fetched_unix: u64 },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherData {
    pub city: String,
    pub lat: f64,
    pub lon: f64,
    pub temp_c: f64,
    pub code: i32,
    pub fetched_unix: u64,
}

pub fn parse_ip_api(json: &str) -> Option<(String, f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if let Some(status) = v.get("status").and_then(|s| s.as_str()) {
        if status != "success" {
            return None;
        }
    }
    let city = v.get("city")?.as_str()?.to_string();
    let lat = v.get("lat")?.as_f64()?;
    let lon = v.get("lon")?.as_f64()?;
    Some((city, lat, lon))
}

pub fn parse_open_meteo(json: &str) -> Option<(f64, i32)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let current = v.get("current")?;
    let temp = current.get("temperature_2m")?.as_f64()?;
    let code = current.get("weather_code")?.as_i64()? as i32;
    Some((temp, code))
}

pub fn wmo_text(code: i32) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing drizzle",
        61 | 63 | 65 => "Rain",
        66 | 67 => "Freezing rain",
        71 | 73 | 75 => "Snow",
        77 => "Snow grains",
        80 | 81 | 82 => "Showers",
        85 | 86 => "Snow showers",
        95 => "Thunderstorm",
        96 | 99 => "Thunderstorm with hail",
        _ => "Unknown",
    }
}

/// Fresh when `now - fetched < 1800 s` and the timestamp is not in the future.
pub fn is_fresh(fetched_unix: u64, now_unix: u64) -> bool {
    now_unix >= fetched_unix && now_unix - fetched_unix < 1800
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn load_cache(path: &Path) -> Option<WeatherData> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

pub fn save_cache(path: &Path, data: &WeatherData) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(data) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

unsafe fn http_get(host: &str, port: u16, path: &str, secure: bool) -> anyhow::Result<String> {
    let agent: Vec<u16> = "DynamicEngine/1.4".encode_utf16().chain(std::iter::once(0)).collect();
    let session = WinHttpOpen(
        PCWSTR(agent.as_ptr()),
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        PCWSTR::null(),
        PCWSTR::null(),
        0,
    );
    if session.is_null() {
        anyhow::bail!("WinHttpOpen failed");
    }
    let session = Handle(session);
    let _ = WinHttpSetTimeouts(session.0, 3000, 3000, 3000, 5000);

    let host_w: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let connect = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0);
    if connect.is_null() {
        anyhow::bail!("WinHttpConnect failed");
    }
    let connect = Handle(connect);

    let verb_w: Vec<u16> = "GET".encode_utf16().chain(std::iter::once(0)).collect();
    let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if secure {
        WINHTTP_FLAG_SECURE
    } else {
        windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpOpenRequest(
        connect.0,
        PCWSTR(verb_w.as_ptr()),
        PCWSTR(path_w.as_ptr()),
        PCWSTR::null(),
        PCWSTR::null(),
        std::ptr::null(),
        flags,
    );
    if request.is_null() {
        anyhow::bail!("WinHttpOpenRequest failed");
    }
    let request = Handle(request);

    WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
    WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;

    let mut status: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    WinHttpQueryHeaders(
        request.0,
        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut status as *mut u32 as *mut c_void),
        &mut status_len,
        std::ptr::null_mut(),
    )?;
    if status != 200 {
        anyhow::bail!("HTTP {status}");
    }

    let mut body: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut read: u32 = 0;
        WinHttpReadData(request.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buf[..read as usize]);
        if body.len() >= 64 * 1024 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub fn fetch() -> anyhow::Result<WeatherData> {
    let ip_json = unsafe { http_get("ip-api.com", 80, "/json/?fields=city,lat,lon", false)? };
    let (city, lat, lon) = parse_ip_api(&ip_json)
        .ok_or_else(|| anyhow::anyhow!("ip-api parse failed: {ip_json}"))?;
    let path = format!(
        "/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code"
    );
    let wx_json = unsafe { http_get("api.open-meteo.com", 443, &path, true)? };
    let (temp_c, code) =
        parse_open_meteo(&wx_json).ok_or_else(|| anyhow::anyhow!("open-meteo parse failed"))?;
    Ok(WeatherData { city, lat, lon, temp_c, code, fetched_unix: now_unix() })
}

/// Worker thread: use a fresh cache when present, otherwise fetch and persist.
pub fn spawn_refresh(core: Arc<AppCore>, cache_path: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("weather".into())
        .spawn(move || {
            let now = now_unix();
            if let Some(data) = load_cache(&cache_path) {
                if is_fresh(data.fetched_unix, now) {
                    *core.weather.lock().unwrap() = WeatherState::Ready {
                        temp_c: data.temp_c,
                        city: data.city,
                        desc: wmo_text(data.code).to_string(),
                        fetched_unix: data.fetched_unix,
                    };
                    return;
                }
            }
            *core.weather.lock().unwrap() = WeatherState::Loading;
            match fetch() {
                Ok(data) => {
                    save_cache(&cache_path, &data);
                    *core.weather.lock().unwrap() = WeatherState::Ready {
                        temp_c: data.temp_c,
                        city: data.city,
                        desc: wmo_text(data.code).to_string(),
                        fetched_unix: data.fetched_unix,
                    };
                }
                Err(e) => {
                    eprintln!("Dynamic Engine: weather fetch failed: {e}");
                    *core.weather.lock().unwrap() = WeatherState::Unavailable;
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmo_table_maps_common_codes() {
        assert_eq!(wmo_text(0), "Clear");
        assert_eq!(wmo_text(3), "Overcast");
        assert_eq!(wmo_text(61), "Rain");
        assert_eq!(wmo_text(71), "Snow");
        assert_eq!(wmo_text(95), "Thunderstorm");
        assert_eq!(wmo_text(999), "Unknown");
    }

    #[test]
    fn parse_ip_api_extracts_city_lat_lon() {
        let ok = r#"{"status":"success","city":"Jakarta","lat":-6.21,"lon":106.85}"#;
        assert_eq!(parse_ip_api(ok), Some(("Jakarta".to_string(), -6.21, 106.85)));
        let no_status = r#"{"city":"Bandung","lat":-6.9,"lon":107.6}"#;
        assert_eq!(parse_ip_api(no_status), Some(("Bandung".to_string(), -6.9, 107.6)));
        let fail = r#"{"status":"fail","message":"private range"}"#;
        assert_eq!(parse_ip_api(fail), None);
    }

    #[test]
    fn parse_open_meteo_extracts_temp_and_code() {
        let json = r#"{"current":{"temperature_2m":29.4,"weather_code":2}}"#;
        assert_eq!(parse_open_meteo(json), Some((29.4, 2)));
    }

    #[test]
    fn parse_handles_missing_fields() {
        assert_eq!(parse_ip_api(r#"{"city":"X"}"#), None);
        assert_eq!(parse_ip_api("not json"), None);
        assert_eq!(parse_open_meteo(r#"{"current":{"temperature_2m":1.0}}"#), None);
        assert_eq!(parse_open_meteo(r#"{"current":null}"#), None);
    }

    #[test]
    fn cache_is_fresh_for_30_minutes() {
        assert!(is_fresh(1000, 1000 + 1799));
        assert!(!is_fresh(1000, 1000 + 1800));
        assert!(!is_fresh(1000, 999));
    }
}
