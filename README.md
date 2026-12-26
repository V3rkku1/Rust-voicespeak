# Voicespeak

Self-hosted group chat as a native desktop app in Rust.

- Accounts, with an invite code to create one
- Text rooms and direct messages with replies, reactions, editing, deleting, search, unread counts and typing notices
- File sharing up to 10 MB, with previews of pictures
- Voice rooms with mute, deafen, push-to-talk, noise suppression and a volume for each person
- Screen share, several at once
- An owner and moderators, who create, rename and delete rooms, delete messages and ban people
- Settings for audio devices, volumes, screen quality, theme, accent and size, kept between runs

## Try it on one computer

Start the server, then the app, each in its own terminal:

    cargo run --release --bin voicespeak-server
    cargo run --release --bin voicespeak

Choose "Create account" in the app. **The first account becomes the owner.**

The first build takes several minutes. The app compiles the Opus and H.264 codecs, so it needs a C/C++ compiler and
CMake. On Debian or Ubuntu:

    sudo apt install build-essential cmake clang pkg-config libasound2-dev libpipewire-0.3-dev \
      libwayland-dev libegl-dev libgbm-dev libdrm-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev \
      libxkbcommon-x11-0 libdbus-1-dev

The server alone needs only a C compiler: `cargo build --release --no-default-features --features server`.

## How hosting works

One computer runs the server. Everyone's app connects to it, and nobody connects to anyone else directly:

    app ──┐                      ┌── accounts, rooms, messages (one database file)
    app ──┼── HTTPS ── server ───┤
    app ──┘                      └── uploaded files

The server passes on every message, voice and screen, and keeps the messages and files. It has to be running for anyone
to talk. Only the server needs an open port. Friends need the app, the server's address and the invite code.

### Over the internet

You need a server that is always on, such as a small rented one with Docker, and a domain name.

1. Point the domain, for example `chat.example.com`, at the server's IP address (a DNS "A" record).
2. Open ports 80 and 443 in the server's firewall.
3. Copy this repository to the server and create a file called `.env` next to `compose.yaml`:

       DOMAIN=chat.example.com
       INVITE=a-long-code-that-nobody-guesses

4. Run `docker compose up -d --build`. Caddy gets an HTTPS certificate by itself.
5. In the app, enter `wss://chat.example.com` as the server and create your account at once, because the first one
   becomes the owner.
6. Give friends the app, the address and the invite code. Without the code nobody can create an account.

At home the same works if your router forwards ports 80 and 443 to the computer. A private network such as Tailscale or
WireGuard avoids the domain and the open ports: use the next section with the address the private network gives you.

### On a home network

    ADDR=0.0.0.0:3000 INVITE=some-code cargo run --release --bin voicespeak-server

Others enter `192.168.1.20:3000`, with the address of your computer. This connection is **not encrypted**: passwords
can be read on the way, so do not open this port to the internet.

### Looking after it

| Task | Command |
| --- | --- |
| Update | `git pull && docker compose up -d --build` |
| See problems | `docker compose logs voicespeak` |
| Someone forgot their password | `docker compose exec voicespeak voicespeak-server reset-password NAME` |
| Back up | `docker compose stop voicespeak && docker compose cp voicespeak:/data backup && docker compose start voicespeak` |

`docker compose down -v` deletes all messages, files and accounts. Without `-v` they stay.

Text and voice need little: about 60 kbit/s for each listener of each person talking. Each shared screen takes about
3 Mbit/s of the server's upload **per viewer**, so 5 people watching one screen need about 15 Mbit/s.

### Settings of the server

| Variable | Meaning | Default |
| --- | --- | --- |
| `INVITE` | Code for creating an account. Without it anyone can | none |
| `ADDR` | Address and port to listen on | `127.0.0.1:3000` |
| `DATA` | Folder for the database and the files | `data` |

## Limits

- Use headphones: there is no echo cancellation.
- Screen share has no sound. It is up to 1920 pixels wide at 15 frames per second, or 1280 at 30.
- There is no end-to-end encryption: whoever runs the server can read and hear everything, direct messages included.
- An account is connected from one device at a time. Connecting from another ends the first connection.
- On Wayland, push-to-talk may work only while the app's window is focused.
- Files stay until their message is deleted. There is no limit on their total size.
