#!/bin/sh
# Test install.sh without privileges or system changes. Stubs log all mutating commands.
# Run with sh packaging/linux/test-install.sh.
set -u

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
mkdir "$work/bin" "$work/files"
touch "$work/files/mon-runner" "$work/files/mon-runner.service"
cp "$here/install.sh" "$work/files/install.sh"
log="$work/log"

stub() {
    printf '#!/bin/sh\n%s\n' "$2" >"$work/bin/$1"
    chmod +x "$work/bin/$1"
}
for command in useradd usermod userdel install rm sleep; do
    stub "$command" "echo \"$command \$*\" >>\"$log\""
done
# Read the account from FAKE_PASSWD (one passwd entry) and FAKE_GROUPS.
stub getent '[ -n "${FAKE_PASSWD:-}" ] && echo "$FAKE_PASSWD"'
stub id 'echo "${FAKE_GROUPS:-mon-runner}"'
# Store systemctl state in a file. FAKE_STATE defaults to inactive.
# FAKE_AFTER_START and FAKE_AFTER_STOP set the state after restart and stop.
# FAKE_STOP_FAILS and FAKE_SHOW_FAILS simulate stop and query failures.
state_file="$work/state"
stub systemctl 'echo "systemctl $*" >>"'"$log"'"
case "$*" in
*show*)
    [ -z "${FAKE_SHOW_FAILS:-}" ] || exit 1
    cat "'"$state_file"'" ;;
*restart*) echo "${FAKE_AFTER_START:-active}" >"'"$state_file"'" ;;
*stop*)
    [ -z "${FAKE_STOP_FAILS:-}" ] || exit 1
    echo "${FAKE_AFTER_STOP:-inactive}" >"'"$state_file"'" ;;
*) true ;;
esac'

failures=0
run() {
    : >"$log"
    echo "${FAKE_STATE:-inactive}" >"$state_file"
    PATH="$work/bin:$PATH" MON_RUNNER_UNIT="${UNIT:-$work/none.service}" \
        /bin/sh "$work/files/install.sh" "$@" >"$work/out" 2>&1
}
expect() {
    if [ "$1" = ok ]; then
        if [ "$2" -ne 0 ]; then
            echo "FAIL: $3 (exit $2)"
            cat "$work/out"
            failures=$((failures + 1))
        fi
    elif [ "$2" -eq 0 ]; then
        echo "FAIL: $3 should have failed"
        failures=$((failures + 1))
    fi
}
logged() { grep -q "$1" "$log"; }
not_logged() { ! grep -q "$1" "$log"; }

ours="mon-runner:x:999:982:Process Monitor runner (managed by install.sh):/nonexistent:/usr/sbin/nologin"
foreign_plain="mon-runner:x:998:981::/nonexistent:/usr/sbin/nologin"
foreign_login="mon-runner:x:1001:1001::/home/mon-runner:/bin/bash"

# A fresh install marks the account and starts the service.
FAKE_PASSWD="" run install
expect ok $? "fresh install"
logged "useradd --system" && logged "managed by install.sh" && logged "systemctl restart" ||
    { echo "FAIL: incomplete installation"; failures=$((failures + 1)); }

# Updates leave the managed account intact.
FAKE_PASSWD=$ours FAKE_STATE=active run install
expect ok $? "update"
not_logged useradd && not_logged usermod || { echo "FAIL: account modified"; failures=$((failures + 1)); }

# Adoption of an unmanaged account requires explicit consent.
FAKE_PASSWD=$foreign_plain run install
expect fail $? "unmanaged account without --adopt-account"
not_logged "install -m" || { echo "FAIL: installed with an unmanaged account"; failures=$((failures + 1)); }
FAKE_PASSWD=$foreign_plain run install --adopt-account
expect ok $? "unmanaged account with --adopt-account"
logged "usermod --comment" || { echo "FAIL: account marker missing"; failures=$((failures + 1)); }

# Reject login shells and additional groups even with --adopt-account.
FAKE_PASSWD=$foreign_login run install --adopt-account
expect fail $? "account with login access"
FAKE_PASSWD=$ours FAKE_GROUPS="mon-runner docker" run install
expect fail $? "account with an extra group"
not_logged "install -m" || { echo "FAIL: installed despite extra groups"; failures=$((failures + 1)); }

# Reject root IDs even with a marker or explicit adoption.
FAKE_PASSWD="mon-runner:x:0:982::/nonexistent:/usr/sbin/nologin" run install --adopt-account
expect fail $? "adopting UID 0"
FAKE_PASSWD="mon-runner:x:0:982:Process Monitor runner (managed by install.sh):/nonexistent:/usr/sbin/nologin" run install
expect fail $? "marked account with UID 0"
FAKE_PASSWD="mon-runner:x:999:0::/nonexistent:/usr/sbin/nologin" run install --adopt-account
expect fail $? "adopting primary GID 0"
not_logged "install -m" && not_logged usermod || { echo "FAIL: used a root account"; failures=$((failures + 1)); }

# Fail installation if the service fails to start.
FAKE_PASSWD=$ours FAKE_AFTER_START=failed run install
expect fail $? "service inactive after startup"

# Delete nothing if the service fails to stop.
touch "$work/unit.service"
UNIT="$work/unit.service" FAKE_PASSWD=$ours FAKE_STATE=active FAKE_STOP_FAILS=1 run remove --purge
expect fail $? "stop failure"
not_logged "rm " && not_logged userdel || { echo "FAIL: deleted files or account after stop failed"; failures=$((failures + 1)); }
UNIT="$work/unit.service" FAKE_PASSWD=$ours FAKE_STATE=active FAKE_AFTER_STOP=deactivating run remove --purge
expect fail $? "service still running after stop"
not_logged userdel || { echo "FAIL: deleted account while service was running"; failures=$((failures + 1)); }
# Stop a loaded unit even when its file is missing.
FAKE_PASSWD=$ours FAKE_STATE=active FAKE_STOP_FAILS=1 run remove --purge
expect fail $? "running unit with missing file"
not_logged "rm " && not_logged userdel || { echo "FAIL: deleted files or account while unit was still running without its file"; failures=$((failures + 1)); }
FAKE_PASSWD=$ours FAKE_STATE=active run remove --purge
expect ok $? "stopped running unit with missing file"
logged "systemctl stop" && logged userdel || { echo "FAIL: did not stop unit with missing file"; failures=$((failures + 1)); }
# Delete nothing if the state query fails.
UNIT="$work/unit.service" FAKE_PASSWD=$ours FAKE_SHOW_FAILS=1 run remove --purge
expect fail $? "state query failure"
not_logged "rm " && not_logged userdel || { echo "FAIL: deleted files or account after state query failed"; failures=$((failures + 1)); }

# An unmanaged account blocks the entire purge.
UNIT="$work/unit.service" FAKE_PASSWD=$foreign_plain run remove --purge
expect fail $? "purge with unmanaged account"
not_logged "systemctl" && not_logged "rm " ||
    { echo "FAIL: removed service with unmanaged account"; failures=$((failures + 1)); }

# A full purge removes the service, executable, data and account.
UNIT="$work/unit.service" FAKE_PASSWD=$ours run remove --purge
expect ok $? "removal with --purge"
logged "rm -rf /var/lib/mon-runner" && logged "userdel mon-runner" ||
    { echo "FAIL: incomplete purge"; failures=$((failures + 1)); }
# Keep data and the account unless --purge is set.
UNIT="$work/unit.service" FAKE_PASSWD=$ours run remove
expect ok $? "removal"
not_logged "/var/lib/mon-runner" && not_logged userdel ||
    { echo "FAIL: deleted data or account without --purge"; failures=$((failures + 1)); }

if [ "$failures" -eq 0 ]; then
    echo "install.sh: all tests passed"
else
    echo "install.sh: $failures failures"
    exit 1
fi
