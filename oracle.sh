#!/bin/bash
# Creates a free server at Oracle Cloud and runs Voicespeak on it. Meant for Cloud Shell, the terminal in Oracle's website.
# Run it again to update, or to go on after it was interrupted. It never deletes anything.
#   curl -fsSL https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/oracle.sh | bash
set -euo pipefail

name=voicespeak
key=~/.ssh/voicespeak
setup=https://raw.githubusercontent.com/V3rkku1/Rust-voicespeak/HEAD/setup.sh

die() { echo "$*" >&2; exit 1; }

# Asks Oracle for one value. Nothing found is an empty answer.
ask() {
    local answer
    answer=$(oci "$@" --raw-output) || return
    [ "$answer" = null ] || echo "$answer"
}

# The newest usable thing of a kind that is called like ours.
find_ours() {
    ask "$@" --compartment-id "$tenancy" --display-name $name --all \
        --query "data[?\"lifecycle-state\"!='TERMINATED' && \"lifecycle-state\"!='TERMINATING'] | [0].id"
}

network() {
    local vcn gateway
    vcn=$(find_ours network vcn list)
    if [ -z "$vcn" ]; then
        vcn=$(ask network vcn create --compartment-id "$tenancy" --display-name $name --cidr-block 10.0.0.0/16 \
            --wait-for-state AVAILABLE --query data.id)
    fi
    gateway=$(find_ours network internet-gateway list --vcn-id "$vcn")
    if [ -z "$gateway" ]; then
        gateway=$(ask network internet-gateway create --compartment-id "$tenancy" --display-name $name --vcn-id "$vcn" \
            --is-enabled true --wait-for-state AVAILABLE --query data.id)
    fi
    oci network route-table update --force >/dev/null \
        --rt-id "$(ask network vcn get --vcn-id "$vcn" --query 'data."default-route-table-id"')" \
        --route-rules '[{"destination":"0.0.0.0/0","destinationType":"CIDR_BLOCK","networkEntityId":"'"$gateway"'"}]'
    # Port 22 is for looking after the server, and lets in only the key made below.
    oci network security-list update --force >/dev/null \
        --security-list-id "$(ask network vcn get --vcn-id "$vcn" --query 'data."default-security-list-id"')" \
        --ingress-security-rules '[
            {"protocol":"6","source":"0.0.0.0/0","tcpOptions":{"destinationPortRange":{"min":22,"max":22}}},
            {"protocol":"6","source":"0.0.0.0/0","tcpOptions":{"destinationPortRange":{"min":443,"max":443}}},
            {"protocol":"1","source":"0.0.0.0/0","icmpOptions":{"type":3,"code":4}}]'
    subnet=$(find_ours network subnet list --vcn-id "$vcn")
    if [ -z "$subnet" ]; then
        subnet=$(ask network subnet create --compartment-id "$tenancy" --display-name $name --vcn-id "$vcn" \
            --cidr-block 10.0.0.0/24 --wait-for-state AVAILABLE --query data.id)
    fi
}

launch() {
    local zones zone shape image size errors
    errors=$(mktemp)
    zones=$(oci iam availability-domain list --compartment-id "$tenancy" --query 'join(`\n`, data[].name)' --raw-output)
    # Half of what is free, then the small kind, which is slower but rarely sold out.
    for shape in VM.Standard.A1.Flex VM.Standard.E2.1.Micro; do
        size=()
        [ $shape != VM.Standard.A1.Flex ] || size=(--shape-config '{"ocpus":1,"memoryInGBs":6}')
        image=$(ask compute image list --compartment-id "$tenancy" --operating-system "Canonical Ubuntu" \
            --operating-system-version 24.04 --shape $shape --sort-by TIMECREATED --sort-order DESC --query 'data[0].id')
        [ -n "$image" ] || continue
        while read -r zone; do
            echo "Trying $shape in $zone"
            if server=$(oci compute instance launch --compartment-id "$tenancy" --display-name $name --shape $shape \
                "${size[@]}" --availability-domain "$zone" --image-id "$image" --subnet-id "$subnet" \
                --assign-public-ip true --ssh-authorized-keys-file $key.pub --no-retry --query data.id --raw-output 2>"$errors" </dev/null); then
                return
            fi
            grep '"message":' "$errors" || cat "$errors"
        done <<<"$zones"
    done
    die "Oracle has no free server left right now. This is common. Run the same command again later."
}

# Goes on when this terminal closes, because the smallest servers take an hour. Then this only watches.
install_on_server() {
    local log=/var/log/voicespeak-setup.log
    "${ssh[@]}" "ubuntu@$address" "sudo bash -s" <<END
if ! systemctl -q is-active voicespeak-setup; then
    install -m 600 /dev/null $log
    systemd-run -q --collect --unit=voicespeak-setup --setenv=ADDRESS=$address --setenv=HOME=/root \
        bash -c 'set -o pipefail; { curl -fsSL $setup | bash; } >>$log 2>&1'
fi
pid=\$(systemctl show -P MainPID voicespeak-setup)
# 0 means it is over.
if [ "\$pid" = 0 ]; then cat $log; else tail -n +1 -f --pid="\$pid" $log; fi
grep -q '^voice://' $log
END
}

main() {
    command -v oci >/dev/null || die "Run this in Cloud Shell: the >_ button at the top of cloud.oracle.com."
    tenancy=${OCI_TENANCY:?is missing. Run this in Cloud Shell at cloud.oracle.com}
    # Servers are free only in the region that was chosen when signing up.
    OCI_CLI_REGION=$(ask iam region-subscription list --query 'data[?"is-home-region"] | [0]."region-name"')
    export OCI_CLI_REGION
    mkdir -p ~/.ssh
    [ -e $key ] || ssh-keygen -q -t ed25519 -N "" -f $key

    local address= tries
    server=$(find_ours compute instance list)
    if [ -z "$server" ]; then
        echo "Creating the network"
        network
        launch
    else
        # Oracle stops servers that had little to do. A running one refuses this, which is fine.
        oci compute instance action --instance-id "$server" --action START >/dev/null 2>&1 || true
    fi
    echo "Waiting for the server to start"
    ssh=(ssh -i $key -o StrictHostKeyChecking=accept-new -o ConnectTimeout=5 -o ServerAliveInterval=30)
    for ((tries = 0; tries < 60; tries++)); do
        # Empty until the server has its address.
        [ -n "$address" ] || address=$(ask compute instance list-vnics --instance-id "$server" \
            --query 'data[0]."public-ip"' 2>/dev/null) || true
        if [ -n "$address" ] && "${ssh[@]}" "ubuntu@$address" true 2>/dev/null </dev/null; then
            install_on_server
            echo "To look after the server: ssh -i $key ubuntu@$address"
            return
        fi
        sleep 5
    done
    die "The server does not answer. In Cloud Shell, choose Network at the top, then Public Network, and run this again."
}

main
