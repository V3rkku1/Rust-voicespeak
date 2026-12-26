#!/bin/bash
# Installs Voicespeak's server on Ubuntu 22.04 or newer and prints the invite link. It then updates itself every
# night to the newest full release, never to a pre-release. Running it again updates at once. Without any full release
# that takes the newest code, and the nightly update does nothing.
#   curl -fsSL https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/setup.sh | sudo bash
# ADDRESS can name the public IP address, and REPO another place to get the code from.
set -euo pipefail

die() { echo "$*" >&2; exit 1; }

# Caddy answers 502 while the server behind it does not run.
answers() {
    local tries code
    for ((tries = 0; tries < 30; tries++)); do
        code=$(curl -sk -o /dev/null -m 5 -w '%{http_code}' https://127.0.0.1/) || true
        case $code in 000 | 502) sleep 1 ;; *) return 0 ;; esac
    done
    return 1
}

# The tag of the newest full release, or nothing if there is none. The apps ask the same.
full_release() {
    local answer code
    answer=$(curl -sS -m 30 -w '\n%{http_code}' "$(git remote get-url origin |
        sed 's|^https://github.com/|https://api.github.com/repos/|')/releases/latest") || return
    code=${answer##*$'\n'}
    case $code in
    200) grep -o '"tag_name": *"[^"]*"' <<<"$answer" | cut -d'"' -f4 ;;
    404) ;;
    *) echo "GitHub answered $code" >&2 && return 1 ;;
    esac
}

# Swaps the containers, and goes back to the previous version with its database if the new one does not start.
replace() {
    local data backup=$PWD/before-update
    data=$(docker volume inspect -f '{{.Mountpoint}}' voicespeak_data 2>/dev/null) || data=
    rm -rf "$backup"
    if [ -n "$data" ] && [ -e "$data/voicespeak.db" ]; then
        docker compose stop
        mkdir "$backup"
        cp -a "$data"/voicespeak.db* "$backup"
    fi
    docker compose up -d
    if answers; then return; fi
    docker compose logs --tail 30 voicespeak >&2
    [ -d "$backup" ] && docker image inspect voicespeak-voicespeak:previous >/dev/null 2>&1 ||
        die "The server did not start."
    docker compose stop
    rm -f "$data"/voicespeak.db*
    cp -a "$backup"/* "$data"
    docker tag voicespeak-voicespeak:previous voicespeak-voicespeak:latest
    docker compose up -d
    die "The new version did not start, so the previous one runs again until there is a newer one."
}

update_every_night() {
    cat >/etc/systemd/system/voicespeak-update.service <<END
[Unit]
Description=Update Voicespeak
Wants=network-online.target
After=network-online.target docker.service

[Service]
Type=oneshot
Environment=HOME=/root UPDATE=1
ExecStart=/bin/bash $PWD/setup.sh
END
    cat >/etc/systemd/system/voicespeak-update.timer <<END
[Unit]
Description=Update Voicespeak every night

[Timer]
OnCalendar=04:00
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
END
    systemctl daemon-reload
    # Only once, so that turning it off lasts.
    [ -e .git/voicespeak-timer ] || systemctl enable -q --now voicespeak-update.timer
    touch .git/voicespeak-timer
}

# A function, so that a download that breaks off runs nothing.
main() {
    [ "$(id -u)" = 0 ] || die "Run this with sudo."
    command -v apt-get >/dev/null || die "This works on Ubuntu 22.04 or newer."
    local repo=${REPO:-https://github.com/V3rkku1/Rust-voicespeak} dir=/opt/voicespeak address=${ADDRESS:-}

    # The nightly update and somebody running this may meet.
    exec 9>/run/voicespeak-setup.lock
    flock 9

    # A new server may still be setting itself up.
    if command -v cloud-init >/dev/null; then cloud-init status --wait >/dev/null || true; fi
    # Compiling needs more memory than the smallest servers have.
    if [ "$(awk '/^(MemTotal|SwapTotal)/ {s += $2} END {print s}' /proc/meminfo)" -lt 2500000 ] && [ ! -e /swapfile ]; then
        fallocate -l 3G /swapfile
        chmod 600 /swapfile
        mkswap /swapfile >/dev/null
        swapon /swapfile
        echo "/swapfile none swap sw 0 0" >>/etc/fstab
    fi

    if [ -z "${UPDATE:-}" ]; then
        export DEBIAN_FRONTEND=noninteractive
        local packages=(ca-certificates curl git openssl)
        docker compose version >/dev/null 2>&1 || packages+=(docker.io docker-compose-v2)
        echo "Installing programs"
        apt-get -qq -o DPkg::Lock::Timeout=600 update
        apt-get -qq -o DPkg::Lock::Timeout=600 install -y "${packages[@]}" >/dev/null
    fi

    [ -d "$dir" ] || git clone -q --depth 1 "$repo" "$dir"
    cd "$dir"
    # The apps update to releases too, so both keep understanding each other.
    local release
    release=$(full_release)
    if [ -z "$release" ] && [ -n "${UPDATE:-}" ]; then
        echo "There is no full release yet"
        return
    fi
    git fetch -q --depth 1 origin "${release:-HEAD}"
    git checkout -q --detach FETCH_HEAD

    # Both stay the same from now on, because invite links contain them.
    umask 077
    mkdir -p pinned
    if [ ! -s pinned/certificate.pem ]; then
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 36500 -subj /CN=voicespeak \
            -addext subjectAltName=DNS:voicespeak -keyout pinned/key.pem -out pinned/certificate.pem 2>/dev/null
    fi
    if [ ! -s .env ]; then
        printf 'COMPOSE_FILE=compose.yaml:pinned.yaml\nDOMAIN=none\nINVITE=%s\n' "$(openssl rand -hex 16)" >.env
    fi
    grep -q pinned.yaml .env || die "This server uses a domain name. Update it with: git pull && docker compose up -d --build"

    local version
    version=$(git rev-parse HEAD)
    if [ "$(cat .git/voicespeak-version 2>/dev/null)" != "$version" ]; then
        echo "Building the server. This takes about 5 minutes, or up to an hour on the smallest servers"
        docker tag voicespeak-voicespeak:latest voicespeak-voicespeak:previous 2>/dev/null || true
        docker compose pull -q --ignore-buildable
        docker compose build -q --pull
        # Written before trying it, because a version that does not start would not start tomorrow either.
        echo "$version" >.git/voicespeak-version
        replace
        # Old layers would fill the disk one day.
        docker image prune -f >/dev/null
        docker builder prune -f --filter until=24h >/dev/null
    else
        docker compose up -d
        answers || die "The server did not start. See: cd $dir && docker compose logs"
    fi
    update_every_night
    [ -z "${UPDATE:-}" ] || return 0

    [ -n "$address" ] || address=$(curl -4fsS https://checkip.amazonaws.com)
    local pin
    pin=$(openssl x509 -in pinned/certificate.pem -outform der | sha256sum | cut -d' ' -f1)
    cat <<END

Voicespeak is running. Open the app, choose Join and paste this link:

voice://$address:443/$pin/$(sed -n 's/^INVITE=//p' .env)

Create your account now: the first one owns the server. Then send the same link to your friends.
END
}

main
