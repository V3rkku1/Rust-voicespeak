#!/bin/bash
# Installs Voicespeak's server on Ubuntu 22.04 or newer and prints the invite link. Run it again to update:
#   curl -fsSL https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/setup.sh | sudo bash
# ADDRESS can name the public IP address, and REPO another place to get the code from.
set -euo pipefail

die() { echo "$*" >&2; exit 1; }

# A function, so that a download that breaks off runs nothing.
main() {
    [ "$(id -u)" = 0 ] || die "Run this with sudo."
    command -v apt-get >/dev/null || die "This works on Ubuntu 22.04 or newer."
    local repo=${REPO:-https://github.com/V3rkku1/Rust-voicespeak} dir=/opt/voicespeak address=${ADDRESS:-}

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

    export DEBIAN_FRONTEND=noninteractive
    local packages=(ca-certificates curl git openssl)
    docker compose version >/dev/null 2>&1 || packages+=(docker.io docker-compose-v2)
    echo "Installing programs"
    apt-get -qq -o DPkg::Lock::Timeout=600 update
    apt-get -qq -o DPkg::Lock::Timeout=600 install -y "${packages[@]}" >/dev/null

    if [ -d "$dir" ]; then
        git -C "$dir" pull -q --ff-only
    else
        git clone -q --depth 1 "$repo" "$dir"
    fi
    cd "$dir"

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

    echo "Building the server. This takes about 5 minutes, or up to an hour on the smallest servers"
    docker compose up -d --build --quiet-pull
    # Any answer will do. This only waits until the server is up.
    curl -sk -o /dev/null --retry 30 --retry-delay 1 --retry-all-errors https://127.0.0.1/ ||
        die "The server did not start. See: cd $dir && docker compose logs"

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
