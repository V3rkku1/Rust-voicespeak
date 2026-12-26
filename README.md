# Voicespeak

Group chat as a native desktop app in Rust. One of you hosts it with a click, the others join with a link.

- **Hosting inside the app**, free, encrypted, without setting anything up on most routers
- Accounts, invite links, profile pictures and a list of all your servers
- Text rooms and direct messages with replies, reactions, editing, deleting, search, unread counts and typing notices
- Mentions with @, clickable links, **bold**, *italic*, `code` and code blocks, pinned messages, and a status for everyone
- Sounds for messages, mentions and people joining or leaving a call
- File sharing up to 10 MB, with previews of pictures. Ctrl+V sends a picture from the clipboard
- Voice rooms with mute, deafen, push-to-talk, noise suppression, a volume for each person and three voice qualities
- Screen share from 144p at 15 frames per second to 4K at 120, several at once, with full screen viewing
- An owner and moderators, who create, rename and delete rooms, delete messages and ban people
- Five themes, any accent color, columns or floating cards, compact messages, corners and size
- Updates itself from this repository's releases

| Key | |
| --- | --- |
| Ctrl+K | Go to a room or person |
| Shift+Enter | New line |
| Tab after @ and some letters | Take the first name |

## Host for your friends

1. Open Voicespeak, choose **Host**, pick a name and password, and press **Start hosting**.
2. Press **Invite friends**, copy the link and send it.
3. They choose **Join** and paste the link.

**Stop hosting** is in the same window and in the menu under the server's name. Closing the app stops it too. Accounts,
messages and files are kept, and the server starts again together with the app.

The app asks your router to open port 47800 (UPnP). If that fails, for example because UPnP is off or because your
internet provider shares one address between customers, the same link still works. The app then connects in the way
Syncthing does, by a public key and without an account: straight through both routers where they allow it, otherwise
over a relay that sees only encrypted data. This uses [iroh](https://www.iroh.computer) and the free relays of its
makers. They limit the speed and promise nothing, so a shared screen can be slow over them. If it is, you can:

- press **Hide my address with a free tunnel**. It downloads Cloudflare's `cloudflared` and goes through their
  network. No account is needed, but the link changes every time you start hosting, and Cloudflare could read the
  traffic; or
- forward TCP port 47800 to your computer in the router's settings, and replace the address in the link with your
  public one; or
- let the friend with the better router host, or use a free server, see below.

**Good to know:** a direct link contains your IP address, so send it only to people you trust. Your computer has to be
on and Voicespeak running for anyone to talk. If your address changes, old links
keep working through the public key.

## Build it

    cargo run --release --bin voicespeak

The first build takes several minutes. The app compiles the Opus and H.264 codecs, so it needs a C/C++ compiler and
CMake. On Debian or Ubuntu:

    sudo apt install build-essential cmake clang pkg-config libasound2-dev libpipewire-0.3-dev \
      libwayland-dev libegl-dev libgbm-dev libdrm-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev \
      libxkbcommon-x11-0 libdbus-1-dev

The server alone needs only a C compiler: `cargo build --release --no-default-features --features server`.

## How hosting works

One computer runs the server, inside somebody's app or on its own. Everyone's app
connects to it, and nobody connects to anyone else directly:

    app ──┐                      ┌── accounts, rooms, messages (one database file)
    app ──┼── HTTPS ── server ───┤
    app ──┘                      └── uploaded files

The server passes on every message, voice and screen, and keeps the messages and files. It has to be running for anyone
to talk. Only the server needs an open port. Friends need the app, the server's address and the invite code.

### Always on, for free, at Oracle Cloud

This needs no domain name, and nobody's computer has to run. This repository has to be public for it.

1. Make an account at [oracle.com/cloud/free](https://www.oracle.com/cloud/free/). It asks for a card to check who you
   are. Choose a region near you, because it cannot be changed later.
2. On [cloud.oracle.com](https://cloud.oracle.com), press the **>_** button at the top and open **Cloud Shell**. At the
   top of the terminal choose **Network**, then **Public Network**.
3. Paste this and press Enter:

       curl -fsSL https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/oracle.sh | bash

4. After about 10 minutes it prints an invite link. In the app choose **Join**, paste it, and create your account at
   once, because the first one becomes the owner. Then send the link to your friends.

The server then updates itself every night between 4 and 5 (UTC), which can interrupt a call for some seconds. Like the
apps, it follows only full releases of this repository, never pre-releases. Until there is a full release it stays as it
is, and only running the command again brings the newest code. If a new
version does not start, the previous one and its database come back. To turn this off, run
`sudo systemctl disable --now voicespeak-update.timer` on the server. `journalctl -u voicespeak-update` shows what
it did. Whoever can change this repository can run code on the server, so protect the GitHub account.

The same command updates the server at once, or goes on where it was interrupted. "Out of host capacity" means that all
free servers are taken at the moment: try again later. If it falls back to the smallest kind, the first start can take
an hour.

Oracle may stop free servers that have little to do for a week, and Voicespeak has little to do. The same command
starts it again, if there is room. Paid ("Pay As You Go") accounts are said to be exempt and still get the free
amount, but can cost money if you use more. Make backups, as shown below, in the folder `/opt/voicespeak`.

On any other server with Ubuntu 22.04 or newer and an open port 443, this does the same:

    curl -fsSL https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/setup.sh | sudo bash

### On a server with a domain name

You need a small rented server with Docker, and a domain name. The smallest one does: the server uses about 10 MB of
memory and hardly any processor time.

1. Point the domain, for example `chat.example.com`, at the server's IP address (a DNS "A" record).
2. Open ports 80 and 443 in the server's firewall.
3. Copy this repository to the server and create a file called `.env` next to `compose.yaml`:

       DOMAIN=chat.example.com
       INVITE=a-long-code-that-nobody-guesses

4. Run `docker compose up -d --build`. Caddy gets an HTTPS certificate by itself.
5. In the app, choose Join, enter `wss://chat.example.com/` followed by your invite code, and create your account at
   once, because the first one becomes the owner.
6. Press **Invite friends** and send the link. Without the code nobody can create an account.

At home the same works if your router forwards ports 80 and 443 to the computer. A private network such as Tailscale or
WireGuard avoids the domain and the open ports: use the next section with the address the private network gives you.

### On a home network

    ADDR=0.0.0.0:3000 INVITE=some-code cargo run --release --bin voicespeak-server

Others join with `192.168.1.20:3000/some-code`, with the address of your computer. This connection is **not encrypted**: passwords
can be read on the way, so do not open this port to the internet.

### Looking after it

| Task | Command |
| --- | --- |
| Update | `git pull && docker compose up -d --build` |
| See problems | `docker compose logs voicespeak` |
| Someone forgot their password | `docker compose exec voicespeak voicespeak-server reset-password NAME` |
| Back up | `docker compose stop voicespeak && docker compose cp voicespeak:/data backup && docker compose start voicespeak` |

`docker compose down -v` deletes all messages, files and accounts. Without `-v` they stay.

### What it costs in bandwidth

Everything passes through the server, so its **upload** is what matters:

| | From the server, for each listener or viewer |
| --- | --- |
| Someone talking | about 30, 55 or 105 kbit/s with the Light, Clear or Studio voice. Silence is not sent |
| 720p at 30 fps | up to 1.9 Mbit/s |
| 1080p at 30 fps | up to 4.3 Mbit/s |
| 1080p at 60 fps | up to 6 Mbit/s |
| 4K at 60 fps | up to 24 Mbit/s |

The bandwidth choice halves or doubles the screen numbers. A screen where nothing moves costs almost nothing.

### Settings of the server

| Variable | Meaning | Default |
| --- | --- | --- |
| `INVITE` | Code for creating an account. With it set, it cannot be changed in the app | a random one, which the server prints |
| `ADDR` | Address and port to listen on | `127.0.0.1:3000` |
| `DATA` | Folder for the database and the files | `data` |

### 4K with the graphics card

The app encodes and decodes screens on the graphics card with FFmpeg. If FFmpeg is not installed, **Set it up** in the
share window downloads it once from [BtbN's builds](https://github.com/BtbN/FFmpeg-Builds), 60 to 180 MB. On macOS run
`brew install ffmpeg` instead. Everyone who sends or watches 4K should do this. It uses NVENC, AMF, Quick Sync, VAAPI
or VideoToolbox, whichever works first, and goes back to the processor if none does or if it fails while sharing.

## Releases and updates

1. Raise `version` in `Cargo.toml`, build once so that `Cargo.lock` follows, commit and push. Version 0.5.0 is ready.
2. Open the **[prefilled release page](https://github.com/V3rkku1/Rust-voicespeak/releases/new?prerelease=1&tag=v0.5.0&target=claude%2Fmagical-keller-01gv7k&title=Voicespeak%200.5.0&body=Voice%2C%20chat%20and%20screen%20share%20for%20you%20and%20your%20friends.%20Host%20it%20yourself%20with%20one%20click%2C%20for%20free.%0A%0A%23%23%20Download%0A%0A-%20%5BWindows%5D%28https%3A%2F%2Fgithub.com%2FV3rkku1%2FRust-voicespeak%2Freleases%2Fdownload%2Fv0.5.0%2Fvoicespeak-windows-x86_64.exe%29%0A-%20%5BLinux%5D%28https%3A%2F%2Fgithub.com%2FV3rkku1%2FRust-voicespeak%2Freleases%2Fdownload%2Fv0.5.0%2Fvoicespeak-linux-x86_64%29%20%28Ubuntu%2024.04%20or%20as%20new%29%0A%0AOn%20a%20Mac%2C%20build%20it%20from%20the%20source%20as%20the%20README%20describes.%0A%0A%23%23%20First%20start%0A%0A-%20%2A%2AWindows%2A%2A%20shows%20%22Windows%20protected%20your%20PC%22%2C%20because%20the%20program%20is%20not%20signed.%20Choose%20More%20info%2C%20then%20Run%20anyway.%0A-%20%2A%2ALinux%2A%2A%3A%20%60chmod%20%2Bx%20voicespeak-linux-x86_64%60%0A%0AAfter%20that%20it%20updates%20itself.%0A%0A%23%23%20New%0A%0A-%20Host%20a%20server%20from%20inside%20the%20app%2C%20and%20invite%20friends%20with%20a%20link%2C%20even%20if%20your%20router%20cannot%20open%20a%20port%0A-%20Free%20hosting%20that%20is%20always%20on%20with%20one%20command%2C%20which%20keeps%20itself%20up%20to%20date%0A-%20Screen%20share%20up%20to%204K%20at%2060%20frames%20per%20second%20and%20more%2C%20encoded%20by%20NVIDIA%2C%20AMD%2C%20Intel%20and%20Apple%20graphics%20cards%0A-%20Clear%20voice%20with%20low%20delay%20and%20noise%20suppression%0A-%20Profile%20pictures%2C%20themes%20and%20accent%20colors%0A-%20Mentions%2C%20links%2C%20formatting%2C%20pinned%20messages%2C%20statuses%2C%20sounds%20and%20pasted%20pictures%0A-%20Direct%20messages%2C%20files%2C%20roles%20and%20saved%20history%0A)**. It is marked as a pre-release, which installed apps and servers do not update to. For a later version change the tag, the title and the list of news, and leave out `prerelease=1` for a full release.
3. Press **Publish release**. That builds the app for Windows, Linux and macOS and adds the files after about 15
   minutes. This needs GitHub Actions. Without it, attach `voicespeak-windows-x86_64.exe` and
   `voicespeak-linux-x86_64` to the page yourself before publishing. The apps look for exactly these names.

Installed apps look for a new release at every start, download it in the background, check it against GitHub's
checksum and offer to restart. This works only while the repository is **public**, and only for people who use the
programs from a release. It can be turned off in the settings. Whoever can publish releases here can run code on
everyone's computer, so protect the GitHub account with two-factor authentication.

The programs are not signed with a paid certificate. Windows shows "Windows protected your PC" the first time: choose
More info, then Run anyway. On macOS and Linux run `chmod +x` on the file first, and on macOS also
`xattr -d com.apple.quarantine`.

## Limits

- Use headphones: there is no echo cancellation.
- Screen share has no sound. Without the graphics card, four cores of a server processor reached about 90 frames per
  second in 1080p and 20 in 4K. The app shows the speed you really get.
- There is no end-to-end encryption: whoever runs the server can read and hear everything, direct messages included.
- A forgotten password can only be reset on a server that runs on its own.
- An account is connected from one device at a time. Connecting from another ends the first connection.
- On Wayland, push-to-talk may work only while the app's window is focused.
- Files stay until their message is deleted. There is no limit on their total size.
