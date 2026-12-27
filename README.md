# Voicespeak

Group chat as a native desktop app in Rust. One of you hosts it with a click, the others join with a link.

- **Hosting inside the app**, free, encrypted, without setting anything up on most routers
- An account that is made on your computer at the first start. After that, a friend's invite link is all you need
- Connected to all your servers at once, with their unread messages and mentions in the list on the left. A call goes
  on while you look at another server
- Text channels and direct messages with replies, editing, deleting, pinning, search and typing notices. Unread
  channels light up, a red number counts mentions, and a line shows where the new messages start
- 1906 color emoji, for messages and reactions, with a picker and `:names:`
- Emoji, stickers and a soundboard of your own for each server, also animated ones, and GIF search
- Threads under messages, voice messages, and sound files that play in the chat
- Polls with up to 10 answers, for one hour to one week
- Events with a time and a voice channel, which tell those who are coming when they begin
- A friends list across all your servers
- Bots and webhooks, and an audit log of what people with permissions did
- Mentions with @, also of roles, @everyone and @here, clickable links, **bold**, *italic*, underlined, ~~struck~~,
  `code`, spoilers, titles, quotes and lists
- Profiles with a picture, a color, some words about yourself and a status. Online, Idle, Do Not Disturb or Invisible
- Channels in categories that fold, with a topic, slow mode, and a limit of people for voice. Private channels are
  visible only to the roles you choose
- Mute a server, a channel or a conversation, mark it as read, and block people
- Sounds for messages, mentions and people joining or leaving a call
- File sharing up to 10 MB, with previews of pictures. Ctrl+V sends a picture from the clipboard
- Voice channels with mute, deafen, push-to-talk, noise suppression, a volume for each person and three voice qualities
- Webcam, next to a shared screen if you like
- Screen share from 144p at 15 frames per second to 4K at 120, several at once, with full screen viewing
- Roles with a color and permissions, which the owner makes and gives: for channels, messages, people and the invite
  link. Moderators have all of these permissions. They can also time people out, disconnect, kick and ban them.
  The owner can hand the server to somebody else, and give it a picture
- Six themes, any accent color, columns or floating cards, compact messages, corners and size
- Updates itself from this repository's releases

| Key | |
| --- | --- |
| Ctrl+K | Go to a channel or person |
| Up in an empty message | Edit your last message |
| Shift+Enter | New line |
| Tab after @ or : and some letters | Take the first name or emoji |
| `/me`, `/spoiler`, `/nick` | Say it in italics, hide it until it is clicked, change your name |

## Your account

The first start asks for your name and, if you like, a picture. Type your user name at GitHub to take both from there.
That only looks up what everybody can see at GitHub. It does not log in, and it does not prove who you are.

The account is a random key in a file on your computer, because there is no central place that could keep it. Every
server gets a password of its own that is made from the key, so you never type one.

- **Copy my recovery code** in the settings, and keep it somewhere safe. On another computer choose **I already have an
  account**, use the same name, and join your servers with their links again. Whoever has the code has your account, and
  without it nobody can bring the account back.
- If you chose a password in an older version, everything goes on as before. On another computer use **Log in** with
  that password.

## Host for your friends

1. Open Voicespeak, press **+**, choose **Host**, and press **Start hosting**.
2. Press **Invite friends**, copy the link and send it.
3. They open Voicespeak, paste the link under **Join**, and are in.

**Stop hosting** is in the same window and in the menu under the server's name. Closing the app stops it too. Accounts,
messages and files are kept, and the server starts again together with the app.

The app asks your router to open port 47800 (UPnP). If that fails, for example because UPnP is off or because your
internet provider shares one address between customers, the same link still works. The app then connects in the way
Syncthing does, by a public key and without an account: straight through both routers where they allow it, otherwise
over a relay that sees only encrypted data. This uses [iroh](https://www.iroh.computer) and the free relays of its
makers. They limit the speed and promise nothing, so a shared screen can be slow over them. If it is, you can:

- press **Hide my address with a free tunnel**. It downloads Cloudflare's `cloudflared` and goes through their
  network. No account is needed, but the link changes every time you start hosting, and Cloudflare could read the
  traffic. Send the new link to your friends then. They right-click the server in the list and choose **It has a new
  link**; or
- forward TCP port 47800 to your computer in the router's settings, and replace the address in the link with your
  public one; or
- let the friend with the better router host, or use a free server, see below.

**Good to know:** a direct link contains your IP address, so send it only to people you trust. Your computer has to be
on and Voicespeak running for anyone to talk. If your address changes, old links
keep working through the public key.

## Extras

- **Emoji, stickers and sounds:** the menu under the server's name, **Server settings**, **Emoji and sounds**. A sound is
  cut to 5 seconds. The note button in a call plays them for everybody.
- **GIFs:** they come from GIPHY, which wants a key. Make a free one at
  [developers.giphy.com](https://developers.giphy.com), choose **API**, and paste it on the same page. The app of
  whoever searches connects to GIPHY, which sees their address and what they search for.
- **Webcam:** the camera button in a call. It needs FFmpeg, which the app offers to download, see
  [below](#4k-with-the-graphics-card).
- **Threads:** right-click a message and choose **Create thread**.
- **Friends:** click somebody's name and choose **Add friend**. The button at the top left shows the friends of all your
  servers. You can write to them only on a server that you share, because there is no central place.

### Bots

The owner adds bots in **Server settings**, **Bots**, and gets a token for each. Whoever has the token can write as the
bot, so keep it secret.

A program that only wants to write something sends one request, as to a webhook of Discord. The page with the token shows
the whole command:

    curl -H "Content-Type: application/json" -d '{"content": "Hello"}' https://chat.example.com/hook/1/TOKEN

A server that runs inside the app has a certificate that nobody signed. Run such a program on the computer that hosts,
with `https://127.0.0.1:47800` and `curl -k`.

A bot that answers connects to `/ws` as the app does. It sends `ClientMsg` and gets `ServerMsg` as JSON, both described
in [src/lib.rs](src/lib.rs). This one needs Node.js 22 or newer, and a server
[that runs on its own](#on-a-home-network) on the same computer:

```js
const token = process.env.TOKEN;
const socket = new WebSocket("ws://127.0.0.1:3000/ws");
const send = (message) => socket.send(JSON.stringify(message));
let me;
socket.onopen = () => send({ Resume: { token } });
socket.onmessage = ({ data }) => {
  if (typeof data !== "string") return; // Voices and pictures.
  const { Welcome, Chat } = JSON.parse(data);
  if (Welcome) me = Welcome.id;
  if (Chat && Chat.author !== me && Chat.text === "!roll") {
    const text = `You rolled ${1 + Math.floor(Math.random() * 6)}`;
    send({ Chat: { place: Chat.place, text, reply: Chat.id, file: null } });
  }
};
```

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

    app ──┐                      ┌── accounts, channels, messages (one database file)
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

4. After about 10 minutes it prints an invite link. In the app choose **Join** and paste it at once, because the first
   one who joins becomes the owner. Then send the link to your friends.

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
5. In the app, choose Join and enter `wss://chat.example.com/` followed by your invite code at once, because the first
   one who joins becomes the owner.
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
| Someone lost their account or password | `docker compose exec voicespeak voicespeak-server reset-password NAME` |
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

1. Raise `version` in `Cargo.toml`, build once so that `Cargo.lock` follows, commit and push. Version 0.7.0 is ready.
2. Open the **[prefilled release page](https://github.com/V3rkku1/Rust-voicespeak/releases/new?tag=v0.7.0&target=claude%2Fmagical-keller-01gv7k&title=Voicespeak%200.7.0&body=Voice%2C%20chat%2C%20webcam%20and%20screen%20share%20for%20you%20and%20your%20friends.%20Host%20it%20yourself%20with%20one%20click%2C%20for%20free.%0A%0A%23%23%20Download%0A%0A%5BVoicespeak%20for%20Windows%5D%28https%3A%2F%2Fgithub.com%2FV3rkku1%2FRust-voicespeak%2Freleases%2Fdownload%2Fv0.7.0%2Fvoicespeak-windows-x86_64.exe%29%0A%0AThe%20file%20appears%20about%2015%20minutes%20after%20this%20release%20is%20published.%20On%20Linux%20and%20macOS%2C%20build%20it%20from%20the%20source%20as%20the%20README%20describes.%0A%0A%23%23%20First%20start%0A%0AWindows%20shows%20%22Windows%20protected%20your%20PC%22%2C%20because%20the%20program%20is%20not%20signed.%20Choose%20More%20info%2C%20then%20Run%20anyway.%0A%0AAfter%20that%20it%20updates%20itself.%0A%0A%23%23%20New%0A%0A-%20Webcam%20in%20calls%2C%20next%20to%20a%20shared%20screen%0A-%20Threads%20under%20messages%0A-%20Voice%20messages%2C%20and%20sound%20files%20that%20play%20in%20the%20chat%0A-%20Emoji%2C%20stickers%20and%20a%20soundboard%20of%20your%20own%20for%20each%20server%0A-%20GIF%20search%2C%20with%20a%20free%20key%20from%20GIPHY%0A-%20Events%20that%20tell%20you%20when%20they%20begin%0A-%20Friends%20list%20across%20all%20your%20servers%0A-%20Bots%20and%20webhooks%0A-%20Audit%20log%0A-%20The%20first%20start%20makes%20your%20account.%20After%20that%2C%20a%20friend%27s%20invite%20link%20is%20all%20you%20need%0A-%20Connected%20to%20all%20your%20servers%20at%20once%2C%20with%20their%20unread%20messages%20and%20mentions%0A-%20Private%20channels%2C%20polls%2C%20roles%2C%20reactions%2C%20categories%2C%20slow%20mode%20and%20time-outs%0A-%20Mute%20servers%20and%20channels%2C%20block%20people%2C%20leave%20servers%2C%20kick%20people%2C%20hand%20over%20a%20server%0A-%20Sharing%20a%20screen%20shares%20its%20sound%20too%20%28Windows%2010%20version%202004%20or%20newer%29%0A%0AEverybody%20needs%20this%20version%2C%20and%20the%20server%20too.%20An%20older%20version%20cannot%20open%20the%20server%27s%20database%20after%20this%20one%20has%20started%2C%20so%20keep%20a%20copy%20if%20you%20may%20want%20to%20go%20back.%0A)**. For a later version change the tag, the title and the list of news. With `&prerelease=1` at the end it becomes a pre-release, which installed apps and servers do not update to.
3. Press **Publish release**. That builds the app for Windows and adds `voicespeak-windows-x86_64.exe` after about 15
   minutes. For other systems, build it from the source. Those apps do not update themselves.

Installed apps look for a new release at every start, download it in the background, check it against GitHub's
checksum and offer to restart. This works only while the repository is **public**, and only for people who use the
programs from a release. It can be turned off in the settings. Whoever can publish releases here can run code on
everyone's computer, so protect the GitHub account with two-factor authentication.

The programs are not signed with a paid certificate. Windows shows "Windows protected your PC" the first time: choose
More info, then Run anyway.

## Limits

- What is new in a version works only if the server has that version too. Older apps can still connect, but do not show
  it. Once a new server has started, its database cannot be opened by an older one.
- Emoji have color in messages, but not while you type them. Skin tones are shown without the tone.
- Use headphones: there is no echo cancellation.
- Sharing the sound of a screen needs Windows 10 version 2004 or newer, and is mono. Everybody can hear it, with any
  system. Without the graphics card, four cores of a server processor reached about 90 frames per
  second in 1080p and 20 in 4K. The app shows the speed you really get.
- There is no end-to-end encryption: whoever runs the server can read and hear everything, direct messages included.
- A lost account or password can only be reset on a server that runs on its own.
- Bots have no commands with / or buttons. They read what people write.
- Emoji and stickers of a server work only on that server. Moving ones have up to 512 KB.
- Blocking hides somebody's messages for you. It does not silence them in a call: turn down their volume there.
- An account is connected from one device at a time. Connecting from another ends the first connection.
- On Wayland, push-to-talk may work only while the app's window is focused.
- Files stay until their message is deleted. There is no limit on their total size.

## Credits

Emoji pictures: [Twemoji](https://github.com/jdecked/twemoji) by Twitter and others,
[CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/), scaled down and put into one sheet. Their names:
[emoji-data](https://github.com/iamcal/emoji-data) by Cal Henderson, MIT. Font: Noto Sans, [OFL](fonts/OFL.txt).
