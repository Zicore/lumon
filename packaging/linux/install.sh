#!/bin/sh
# Run on Linux with sudo. For installation, put mon-runner and mon-runner.service
# in the same directory as this script.
#
#   sudo sh install.sh install                  Install or update, then start the service.
#   sudo sh install.sh install --adopt-account  Adopt a compatible existing account.
#   sudo sh install.sh remove                   Remove the service and binary. Keep recordings.
#   sudo sh install.sh remove --purge           Also remove recordings and the system user.
#
# The account comment marks a mon-runner account created or explicitly adopted by
# this installer. Never use or remove an unrelated account with the same name.
set -eu

here=$(dirname "$0")
action=${1:-install}
option=${2:-}
account=mon-runner
marker="Process Monitor runner (managed by install.sh)"
# Override the unit path only for tests.
unit=${MON_RUNNER_UNIT:-/etc/systemd/system/mon-runner.service}

fail() {
    echo "Error: $*" >&2
    exit 1
}

# Require a system account with no login, home directory or additional groups.
# Reject UID 0 and GID 0.
account_is_plain() {
    entry=$(getent passwd "$account") || return 1
    uid=$(echo "$entry" | cut -d: -f3)
    gid=$(echo "$entry" | cut -d: -f4)
    home=$(echo "$entry" | cut -d: -f6)
    shell=$(echo "$entry" | cut -d: -f7)
    case "$uid$gid" in '' | *[!0-9]*) return 1 ;; esac
    [ "$uid" -gt 0 ] && [ "$gid" -gt 0 ] || return 1
    uid_min=$(awk '$1 == "UID_MIN" { print $2 }' /etc/login.defs 2>/dev/null)
    [ "$uid" -lt "${uid_min:-1000}" ] || return 1
    [ "$home" = /nonexistent ] || return 1
    case "$shell" in */nologin | */false) ;; *) return 1 ;; esac
    [ "$(id -Gn "$account")" = "$account" ] || return 1
}

# Check the unit state even if the file is gone. Abort on query failure.
# Remove files only after confirming that the service has stopped.
active_state() {
    state=$(systemctl show --property=ActiveState --value mon-runner.service) ||
        fail "Could not query the service state"
    [ -n "$state" ] || fail "Unknown service state"
    echo "$state"
}

is_stopped() {
    case "$1" in inactive | failed) return 0 ;; *) return 1 ;; esac
}

account_is_ours() {
    [ "$(getent passwd "$account" | cut -d: -f5)" = "$marker" ] && account_is_plain
}

prepare_account() {
    if ! getent passwd "$account" >/dev/null; then
        useradd --system --user-group --no-create-home --home-dir /nonexistent \
            --shell /usr/sbin/nologin --comment "$marker" "$account"
        return
    fi
    if account_is_ours; then
        return
    fi
    if [ "$option" = --adopt-account ] && account_is_plain; then
        usermod --comment "$marker" "$account"
        echo "Adopted existing account $account"
        return
    fi
    if account_is_plain; then
        fail "This installer does not manage the existing $account account. Review it before using --adopt-account."
    fi
    fail "The existing $account account has incompatible privileges. Check its IDs, login shell, home directory and group memberships."
}

case "$action" in
install)
    [ -f "$here/mon-runner" ] && [ -f "$here/mon-runner.service" ] ||
        fail "Both mon-runner and mon-runner.service must be next to install.sh"
    prepare_account
    install -m 0755 -o root -g root "$here/mon-runner" /usr/local/bin/mon-runner
    install -m 0644 -o root -g root "$here/mon-runner.service" "$unit"
    systemctl daemon-reload
    systemctl enable mon-runner.service
    # Restart on updates too. SIGTERM finalizes the current recording first.
    systemctl restart mon-runner.service
    sleep 3
    [ "$(active_state)" = active ] || {
        systemctl --no-pager --lines=20 status mon-runner.service >&2 || true
        fail "Service is not running"
    }
    systemctl --no-pager --lines=5 status mon-runner.service
    ;;
remove)
    # Abort the entire purge if the account belongs to another installation.
    if [ "$option" = --purge ] && getent passwd "$account" >/dev/null && ! account_is_ours; then
        fail "This installer does not manage $account. Nothing was removed."
    fi
    # Wait for the service to stop before deleting anything. A loaded unit can
    # still be running after its file disappears.
    if [ -f "$unit" ]; then
        systemctl disable mon-runner.service || fail "Could not disable the service"
    fi
    state=$(active_state)
    if ! is_stopped "$state"; then
        systemctl stop mon-runner.service || fail "Could not stop the service"
        state=$(active_state)
        is_stopped "$state" || fail "Service is still running ($state)"
    fi
    if [ -f "$unit" ]; then
        rm -f "$unit"
        systemctl daemon-reload
    else
        echo "No unit file installed"
    fi
    rm -f /usr/local/bin/mon-runner
    if [ "$option" = --purge ]; then
        rm -rf /var/lib/mon-runner
        if getent passwd "$account" >/dev/null; then
            userdel "$account" || fail "Could not delete account $account"
        fi
    fi
    echo "Removed mon-runner"
    ;;
*)
    echo "Usage: sudo sh install.sh install [--adopt-account] | remove [--purge]" >&2
    exit 2
    ;;
esac
