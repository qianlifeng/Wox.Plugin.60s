# Wox.Plugin.60s

Daily 60-second news for Wox, powered by https://github.com/vikiboss/60s (Rust WASM plugin).

![screenshot](https://raw.githubusercontent.com/qianlifeng/Wox.Plugin.60s/refs/heads/main/screenshot.png)

## Usage

- `60s` — show today's news with a date/tip header.
- `60s <keyword>` — filter headlines by keyword.
- Enter searches the headline on Google; the action panel can copy it.
- Responses are cached for 10 minutes.

## Build

```
make test      # cargo test
make package   # builds wasm32-wasip1 and packages wox.plugin.60s.wox
```
