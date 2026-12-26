# Voicespeak

Self-hosted group chat as a native desktop app in Rust.

- Text rooms with replies, reactions, editing, deleting, search, unread counts and typing notices
- Voice rooms with mute, deafen, noise suppression and a volume for each person
- Screen share, several at once
- Settings for audio devices, volumes, screen quality, theme, accent and size, kept between runs

Start the server, then the app, each in its own terminal:

    PASSWORD=choose-a-long-one cargo run --release --bin voicespeak-server
    cargo run --release

The first build takes several minutes. It compiles the Opus and H.264 codecs, so it needs a C/C++ compiler and CMake.
On Debian or Ubuntu:

    sudo apt install build-essential cmake clang pkg-config libasound2-dev libpipewire-0.3-dev \
      libwayland-dev libegl-dev libgbm-dev libdrm-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev \
      libxkbcommon-x11-0 libdbus-1-dev

## Letting others join

The server listens on `127.0.0.1:3000`. Set `ADDR` (for example `0.0.0.0:3000`) to listen elsewhere.
Plain connections are not encrypted, so over the internet put an HTTPS reverse proxy in front, for example
`caddy reverse-proxy --from chat.example.com --to 127.0.0.1:3000`, and enter `wss://chat.example.com` in the app.

## Limits

- Use headphones: there is no echo cancellation.
- Screen share has no sound. It is up to 1920 pixels wide at 15 frames per second, or 1280 at 30.
- Everything passes through the server, which can therefore see and hear it. Each shared screen uses about
  3 Mbit/s of server upload per viewer.
- Message history is the last 200 per room, in memory. A restart clears it.
- There are no accounts: anyone with the password can use any name, and after reconnecting you can no longer
  edit or delete your earlier messages.
- Rooms are the `ROOMS` and `VOICE_ROOMS` lists in `src/bin/voicespeak-server.rs`.
