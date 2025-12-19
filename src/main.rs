use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use chrono::TimeZone;
use chrono_tz::Europe::Zurich;
use reqwest::blocking::Client;
use serde::{Deserialize, Deserializer, Serialize};

const API_ENDPOINT: &str = "https://api.aprs.fi/api/get";

#[derive(Debug, Deserialize)]
struct Config {
    callsigns: Vec<String>,
    api_key: String,
    telegram_bot_token: Option<String>,
    telegram_chat_id: Option<String>,
    sleep_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ApiResponse {
    #[serde(default)]
    entries: Vec<ApiEntry>,
}

#[derive(Debug, Deserialize)]
struct ApiEntry {
    name: Option<String>,
    lasttime: Option<String>,
    #[serde(default, deserialize_with = "deserialize_f64_opt")]
    lat: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_f64_opt")]
    lng: Option<f64>,
}

#[derive(Debug, Serialize)]
struct AgeBreakdown {
    months: i64,
    weeks: i64,
    days: i64,
    hours: i64,
    minutes: i64,
}

#[derive(Debug, Serialize)]
struct MinimalOutput {
    callsign: String,
    lasttime: Option<String>,
    lat: Option<f64>,
    lng: Option<f64>,
    age: Option<AgeBreakdown>,
}

fn config_path() -> Result<PathBuf, String> {
    if let Ok(path) = env::var("APRSTRACKER_CONFIG") {
        return Ok(PathBuf::from(path));
    }

    let home = env::var("HOME").map_err(|_| "HOME environment variable not set")?;
    Ok(Path::new(&home).join(".aprs_tracker"))
}

fn load_config_from_path(path: &Path) -> Result<Config, String> {
    let content =
        fs::read_to_string(path).map_err(|err| format!("Config read failed: {path:?}: {err}"))?;
    toml::from_str(&content).map_err(|err| format!("Config parse failed: {path:?}: {err}"))
}

fn fetch_aprs(client: &Client, callsigns: &[String], api_key: &str) -> Result<ApiResponse, String> {
    let mut url = reqwest::Url::parse(API_ENDPOINT)
        .map_err(|err| format!("API URL invalid: {err}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("what", "loc");
        pairs.append_pair("apikey", api_key);
        pairs.append_pair("format", "json");
        pairs.append_pair("name", &callsigns.join(","));
    }
    println!("API URL: {}", url);

    let response = client
        .get(url)
        .send()
        .map_err(|err| format!("APRS request failed: {err}"))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|err| format!("APRS response read failed: {err}"))?;

    if !status.is_success() {
        return Err(format!("APRS API status {status}, body={body:?}"));
    }

    serde_json::from_str(&body).map_err(|err| format!("APRS JSON parse failed: {err}"))
}

fn deserialize_f64_opt<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("invalid number for f64"))
            .map(Some),
        serde_json::Value::String(text) => text
            .parse::<f64>()
            .map(Some)
            .map_err(|_| serde::de::Error::custom("invalid string for f64")),
        _ => Err(serde::de::Error::custom("invalid type for f64")),
    }
}

fn age_breakdown(age_seconds: i64) -> AgeBreakdown {
    let minute = 60;
    let hour = 60 * minute;
    let day = 24 * hour;
    let week = 7 * day;
    let month = 30 * day;

    let months = age_seconds / month;
    let mut rem = age_seconds % month;
    let weeks = rem / week;
    rem %= week;
    let days = rem / day;
    rem %= day;
    let hours = rem / hour;
    rem %= hour;
    let minutes = rem / minute;

    AgeBreakdown {
        months,
        weeks,
        days,
        hours,
        minutes,
    }
}

fn send_telegram_message(
    client: &Client,
    text: &str,
    bot_token: Option<&str>,
    chat_id: Option<&str>,
) -> Result<(), String> {
    let Some(token) = bot_token else {
        println!("Telegram credentials missing; message not sent.");
        return Ok(());
    };
    let Some(chat_id) = chat_id else {
        println!("Telegram credentials missing; message not sent.");
        return Ok(());
    };

    let url = format!("https://api.telegram.org/bot{token}/sendMessage");
    let params = [
        ("chat_id", chat_id),
        ("text", text),
        ("parse_mode", "Markdown"),
    ];

    let response = client
        .post(url)
        .form(&params)
        .send()
        .map_err(|err| format!("Telegram request failed: {err}"))?;

    let status = response.status();
    let body = response
        .text()
        .map_err(|err| format!("Telegram response read failed: {err}"))?;

    if !status.is_success() {
        return Err(format!("Telegram API status {status}, body={body:?}"));
    }

    println!("Telegram message sent.");
    Ok(())
}

fn main() -> Result<(), String> {
    let config_path = config_path()?;
    let mut config = load_config_from_path(&config_path)?;
    if config.callsigns.is_empty() {
        return Err("Keine Rufzeichen in config.toml (callsigns).".to_string());
    }
    if config.api_key.trim().is_empty() {
        return Err("APRS API-Key fehlt in config.toml (api_key).".to_string());
    }

    let mut sleep_seconds = config.sleep_seconds.unwrap_or(60);
    let mut bot_token = env::var("TELEGRAM_BOT_TOKEN")
        .ok()
        .or(config.telegram_bot_token.clone());
    let mut chat_id =
        env::var("TELEGRAM_CHAT_ID").ok().or(config.telegram_chat_id.clone());

    let client = Client::new();
    let mut last_positions: HashMap<String, (f64, f64)> = HashMap::new();

    loop {
        match load_config_from_path(&config_path) {
            Ok(new_config) => {
                if new_config.callsigns.is_empty() {
                    println!("Keine Rufzeichen in config.toml (callsigns).");
                } else if new_config.api_key.trim().is_empty() {
                    println!("APRS API-Key fehlt in config.toml (api_key).");
                } else {
                    config = new_config;
                    sleep_seconds = config.sleep_seconds.unwrap_or(60);
                    bot_token = env::var("TELEGRAM_BOT_TOKEN")
                        .ok()
                        .or(config.telegram_bot_token.clone());
                    chat_id =
                        env::var("TELEGRAM_CHAT_ID").ok().or(config.telegram_chat_id.clone());
                    last_positions.retain(|callsign, _| config.callsigns.contains(callsign));
                }
            }
            Err(err) => {
                println!("Failed to reload config: {err}");
            }
        }
        println!("Calling API for {}...", config.callsigns.join(", "));
        let data = match fetch_aprs(&client, &config.callsigns, &config.api_key) {
            Ok(data) => data,
            Err(err) => {
                println!("APRS request failed: {err}");
                println!("Waiting {sleep_seconds} seconds for next request...");
                thread::sleep(Duration::from_secs(sleep_seconds));
                continue;
            }
        };
        if data.entries.is_empty() {
            println!("No entries found in response.");
            println!("Waiting {sleep_seconds} seconds for next request...");
            thread::sleep(Duration::from_secs(sleep_seconds));
            continue;
        }

        for entry in data.entries {
            let Some(callsign) = entry.name else {
                println!("Antwort ohne Rufzeichen erhalten; übersprungen.");
                continue;
            };

            let lasttime_ts = entry
                .lasttime
                .as_deref()
                .and_then(|value| value.parse::<i64>().ok());
            let now_ts = chrono::Utc::now().timestamp();

            let (age_human, lasttime_display) = if let Some(ts) = lasttime_ts {
                let age_seconds = now_ts.saturating_sub(ts);
                let age = age_breakdown(age_seconds);
                let utc = chrono::Utc.timestamp_opt(ts, 0).single();
                let display = utc.map(|utc_time| {
                    Zurich
                        .from_utc_datetime(&utc_time.naive_utc())
                        .format("%d.%m.%Y %H:%M Uhr")
                        .to_string()
                });
                (Some(age), display)
            } else {
                (None, None)
            };

            let minimal = MinimalOutput {
                callsign: callsign.clone(),
                lasttime: lasttime_display.clone(),
                lat: entry.lat,
                lng: entry.lng,
                age: age_human,
            };
            let rendered =
                serde_json::to_string_pretty(&minimal).map_err(|err| err.to_string())?;
            println!("{rendered}");

            let current_position = match (entry.lat, entry.lng) {
                (Some(lat), Some(lng)) => Some((lat, lng)),
                _ => None,
            };
            let previous_position = last_positions.get(&callsign).copied();

            if let Some((lat, lng)) = current_position {
                if Some((lat, lng)) != previous_position {
                    let coords = format!("{}, {}", lat, lng);
                    let aprs_call_input = format!("a/{callsign}");
                    let aprs_call = urlencoding::encode(&aprs_call_input);
                    let aprs_link = format!("https://aprs.fi/#!z=11&call={aprs_call}");
                    let message = format!(
                        "*Rufzeichen:* {callsign}\n*Zeit:* {}\n*Koordinaten:* {coords}\n[Karte anzeigen]({aprs_link})",
                        lasttime_display.unwrap_or_else(|| "-".to_string()),
                    );
                    if let Err(err) = send_telegram_message(
                        &client,
                        &message,
                        bot_token.as_deref(),
                        chat_id.as_deref(),
                    ) {
                        println!("Failed to send Telegram message: {err}");
                    }
                    last_positions.insert(callsign, (lat, lng));
                } else {
                    println!("Position für {callsign} unverändert; keine Nachricht gesendet.");
                }
            } else {
                println!("Koordinaten für {callsign} unbekannt; keine Nachricht gesendet.");
            }
        }

        println!("Waiting {sleep_seconds} seconds for next request...");
        thread::sleep(Duration::from_secs(sleep_seconds));
    }
}
