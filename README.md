# APRS Tracker

This project fetches position data from aprs.fi and optionally sends Telegram
notifications when a position changes. The configuration is loaded from a file
in the user directory and can be updated at runtime.

## Requirements

- Rust (Cargo)
- Network access to `https://api.aprs.fi` (and optionally `https://api.telegram.org`)

## Configuration

Default path: `~/.aprs_tracker`  
Override via environment variable: `APRSTRACKER_CONFIG=/path/to/config`

Example:

```toml
callsigns = [
  "HB3XCO",
  "HB3XCO-5",
  "HB9FID"
]

api_key = "YOUR_APRS_API_KEY"
telegram_bot_token = "YOUR_TELEGRAM_BOT_TOKEN"
telegram_chat_id = "YOUR_TELEGRAM_CHAT_ID"

sleep_seconds = 60
```

Telegram credentials can also be provided via environment variables:

- `TELEGRAM_BOT_TOKEN`
- `TELEGRAM_CHAT_ID`

## Build and Run

```sh
cargo run
```

Release build:

```sh
cargo build --release
```

## Behavior

- The config file is reloaded before each API request, so callsign or token
  changes apply without restart.
- On network errors, the program waits `sleep_seconds` and retries.
