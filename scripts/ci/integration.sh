#!/bin/bash
# End-to-end test on a real macOS without a phone. It changes the system's network settings and
# launchd jobs, so it only runs in CI. Usage: scripts/ci/integration.sh path/to/binary
# Written for bash 3.2, which is what macOS ships.
# Redirects after sudo are meant to stay ours; `ls -le` is the only way to see an access list.
# shellcheck disable=SC2010,SC2015,SC2024
set -u

die() { printf 'integration: %s\n' "$*" >&2; exit 2; }

[ -n "${CI:-}" ] || die "refusing to run outside CI (\$CI is unset): this changes network settings"
[ $# -eq 1 ] && [ -f "$1" ] && [ -x "$1" ] || die "usage: $0 path/to/usb-android-tethering"
[ "$(uname -s)" = Darwin ] || die "macOS only"
[ "$(id -u)" -ne 0 ] || die "run as a normal user with passwordless sudo, not as root"
sudo -n true || die "passwordless sudo is required"
command -v jq >/dev/null || die "jq is required"

NAME=usb-android-tethering
LABEL=com.usb-android-tethering
PLIST=/Library/LaunchDaemons/$LABEL.plist
BIN=/Library/PrivilegedHelperTools/$NAME
LOG=/var/log/$NAME.log
STATE=/var/run/$NAME.json
ID=0A5B7E7E-7E7E-4A4A-8D8D-0000000A7070
SERVICE="USB Android Tethering"

[ ! -e "$PLIST" ] && [ ! -e "$BIN" ] || die "$NAME is already installed here; not touching it"

# The status command only recognises a process with this file name. Owned by us and writable
# by everyone, so that install must not carry either over.
WORK=$(mktemp -d /tmp/uat-it.XXXXXX) || die "mktemp failed"
T=$WORK/$NAME
cp "$1" "$T" && chmod 777 "$T" || die "cannot copy the binary"

FAILS=0

# ---- reading the system ------------------------------------------------------------------

# scutil --prefs with one command per argument.
prefs() { printf '%s\n' "$@" quit | sudo -n /usr/sbin/scutil --prefs; }
current_set() { prefs 'get /' d.show | sed -n 's/^ *CurrentSet : //p'; }
# The service order of the current network location, on one line.
order() {
    prefs "get $(current_set)/Network/Global/IPv4" d.show |
        awk '/ServiceOrder :/ {f = 1; next} f && /}/ {exit} f {printf "%s ", $3}'
}
services() {
    prefs 'list /NetworkServices' | sed -n 's#.*= /NetworkServices/\([^/]*\)$#\1#p' | sort
}
# Every mention of our service: the definition and its link in any network location.
ours() {
    services | grep -x "$ID"
    for s in $(prefs 'list /Sets' | sed -n 's#.*= \(/Sets/[^/]*\)$#\1#p'); do
        prefs "list $s/Network/Service" | grep -F "$ID"
    done
}
# ps is setuid and shows root's command lines; the snapshot is taken before grep starts.
procs() {
    local all
    all=$(ps -axwwo pid=,command=)
    printf '%s\n' "$all" | grep -F -- "$1"
}
status_json() { "$T" status --json 2>/dev/null; }
jqs() { status_json | jq -e "$@" >/dev/null 2>&1; }
daemon_pid() {
    sudo -n launchctl print "system/$LABEL" 2>/dev/null | sed -n 's/^[[:space:]]*pid = //p'
}
loaded() { sudo -n launchctl print "system/$LABEL" >/dev/null 2>&1; }
has_feth() { ifconfig feth7070 >/dev/null 2>&1 || ifconfig feth7071 >/dev/null 2>&1; }

# ---- reporting ---------------------------------------------------------------------------

ok() { printf 'ok    %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; FAILS=$((FAILS + 1)); }

# check DESCRIPTION COMMAND...: the command is evaluated once.
check() {
    local desc=$1
    shift
    if "$@"; then ok "$desc"; else fail "$desc"; fi
}

# wait_for DESCRIPTION SECONDS COMMAND...: polls until the command succeeds.
wait_for() {
    local desc=$1 end=$((SECONDS + $2))
    shift 2
    until "$@"; do
        if [ $SECONDS -ge $end ]; then
            fail "$desc"
            return 1
        fi
        sleep 0.2
    done
    ok "$desc"
}

not() { ! "$@"; }
same() {
    [ "$1" = "$2" ] && return 0
    printf '      expected: %s\n      got:      %s\n' "$2" "$1"
    return 1
}
contains() {
    grep -q -F -- "$2" "$1" && return 0
    printf '      %s does not contain "%s":\n' "$1" "$2"
    sed 's/^/      | /' "$1"
    return 1
}

dump() {
    local f
    echo "---------------- state ----------------"
    for f in "$WORK"/*.log; do
        [ -f "$f" ] && { echo "--- $f"; tail -n 40 "$f"; }
    done
    echo "--- $LOG"; sudo -n tail -n 80 "$LOG" 2>&1
    echo "--- status --json"; status_json
    echo "--- status file"; cat "$STATE" 2>&1; echo
    echo "--- launchctl print"; sudo -n launchctl print "system/$LABEL" 2>&1 | head -n 40
    echo "--- plist"; cat "$PLIST" 2>&1
    echo "--- files"; ls -le "$BIN" "$BIN.new" "$PLIST" "$STATE" "$LOG" 2>&1
    echo "--- processes"; procs "$NAME"
    echo "--- service order"; order; echo
    echo "--- network services"; services
    echo "--- interfaces"; ifconfig -l
    echo "---------------------------------------"
}

SEEN=0
section() {
    # State is printed at the end of a failed section, before later steps change it.
    [ $FAILS -gt $SEEN ] && dump
    SEEN=$FAILS
    printf '\n== %s\n' "$*"
}

# ---- restoring the machine ---------------------------------------------------------------

restore() {
    local rc=$? pid
    trap - EXIT
    trap '' INT TERM
    if [ $FAILS -gt $SEEN ]; then
        dump
    elif [ "$rc" -ne 0 ] && [ $FAILS -eq 0 ]; then
        echo "script aborted (status $rc)"
        dump
    fi
    sudo -n launchctl enable "system/$LABEL" >/dev/null 2>&1
    loaded && sudo -n launchctl bootout "system/$LABEL" >/dev/null 2>&1
    for pid in $( { procs "$WORK"; procs "$BIN"; } | awk '{print $1}'); do
        sudo -n kill -9 "$pid" 2>/dev/null
    done
    sudo -n "$T" uninstall --purge >/dev/null 2>&1
    sudo -n rm -f "$PLIST" "$BIN" "$BIN.new" "$STATE" "$LOG" "$LOG.1"
    sudo -n ifconfig feth7070 destroy 2>/dev/null
    sudo -n ifconfig feth7071 destroy 2>/dev/null
    rm -rf "$WORK"
    exit "$rc"
}

ORIG_ORDER=$(order)
ORIG_SERVICES=$(services)
[ -n "$ORIG_SERVICES" ] || die "cannot read the network services"
[ -z "$(ours)" ] || die "the network service already exists; not touching it"
has_feth && die "feth7070/7071 already exist; not touching them"
[ -z "$(procs "$NAME run")" ] || die "a tether is already running"
trap restore EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---- without root ------------------------------------------------------------------------

section "commands without root"
"$T" status >"$WORK/status.log" 2>&1
check "status exits 0" same $? 0
check "status says nothing is running" contains "$WORK/status.log" "not running"
status_json >"$WORK/status.json"
check "status --json exits 0" same $? 0
check "status --json is the expected JSON" jq -e \
    '.service_installed == false and .running == null and .daemon_pid == null and .usb_error == null' \
    "$WORK/status.json"
"$T" devices >"$WORK/devices.log" 2>&1
check "devices exits 0" same $? 0
"$T" devices --json >"$WORK/devices.json" 2>"$WORK/devices-json.log"
check "devices --json exits 0" same $? 0
check "devices --json is a JSON array" jq -e 'type == "array"' "$WORK/devices.json"
"$T" diagnose >"$WORK/diagnose.log" 2>&1
check "diagnose exits 0" same $? 0
check "diagnose prints a report" test -s "$WORK/diagnose.log"
"$T" run >"$WORK/noroot.log" 2>&1
check "run without root fails" same $? 1
check "it says why" contains "$WORK/noroot.log" "needs administrator rights"
check "it says what to type" contains "$WORK/noroot.log" "sudo "

# ---- foreground run ----------------------------------------------------------------------

SUDO_PID=
TPID=
exited() {
    case $(ps -o state= -p "$1" 2>/dev/null) in
        '' | Z*) return 0 ;;
        *) return 1 ;;
    esac
}
no_procs() { [ -z "$(procs "$1")" ]; }

# start_run LOGNAME [BINARY]: `sudo run`, then wait until it reports waiting for a phone.
start_run() {
    local bin=${2:-$T}
    sudo -n "$bin" run >"$WORK/$1.log" 2>&1 &
    SUDO_PID=$!
    TPID=
    wait_for "run reaches the waiting phase" 20 jqs '.running.phase == "waiting"' || return 1
    TPID=$(status_json | jq -r '.running.pid')
    wait_for "crash guard is running" 5 not no_procs "__guard $TPID"
}

# Signals the tether itself: a background job's sudo may not relay SIGINT.
stop_run() {
    local sig=$1
    if [ -z "$TPID" ]; then
        fail "no tether to send SIG$sig to"
        for p in $(procs "$WORK" | awk '{print $1}'); do sudo -n kill -9 "$p" 2>/dev/null; done
        return
    fi
    sudo -n kill "-$sig" "$TPID"
    if wait_for "SIG$sig stops run within 5 s" 5 exited "$SUDO_PID"; then
        wait "$SUDO_PID"
        check "run exits 0 after SIG$sig" same $? 0
    else
        sudo -n kill -9 "$TPID"
    fi
    wait_for "no process is left (guard included)" 10 no_procs "$WORK"
    check "status file is removed" test ! -e "$STATE"
    check "no network service is left" same "$(ours)" ""
    check "no feth interface is left" not has_feth
    check "service order is unchanged" same "$(order)" "$ORIG_ORDER"
}

# second_run_refused PREFIX: another `run` must give up naming the running pid.
second_run_refused() {
    local second
    sudo -n "$T" run >"$WORK/second.log" 2>&1 &
    second=$!
    # 15 s: a run that misses the status file still waits 10 s for the instance lock.
    if wait_for "${1}a second run exits" 15 exited "$second"; then
        wait "$second"
        check "${1}a second run fails" same $? 1
        check "${1}it says one is already running" \
            contains "$WORK/second.log" "already running (pid $TPID)"
    else
        for p in $(procs "$T run" | awk '{print $1}'); do
            [ "$p" = "$TPID" ] || sudo -n kill -9 "$p" 2>/dev/null
        done
    fi
}

section "sudo run, second run, SIGINT"
if start_run int; then
    check "status --json shows the running tether" jqs \
        ".running.pid == $TPID and .service_installed == false"
    check "log says it is waiting" contains "$WORK/int.log" "waiting for an Android phone"
    second_run_refused ""
    check "the first run survives it" jqs ".running.pid == $TPID"
fi
stop_run INT

section "SIGTERM"
start_run term
stop_run TERM

# Open question: does proc_pidpath still name a process whose file was renamed over or removed?
# If not, a live tether reads as "not running" after `install` or `brew upgrade`.
section "OPEN QUESTION: binary replaced or deleted under a running tether"
R=$WORK/replaced/$NAME
if mkdir "$WORK/replaced" && cp "$T" "$R" && start_run replaced "$R"; then
    check "[binary replaced by mv] copy over the running file" cp "$T" "$R.new"
    check "[binary replaced by mv] rename it into place" mv -f "$R.new" "$R"
    check "[binary replaced by mv] status --json still shows the running pid" \
        same "$(status_json | jq -r '.running.pid')" "$TPID"
    second_run_refused "[binary replaced by mv] "
    check "[binary deleted] remove the running file" rm -f "$R"
    check "[binary deleted] status --json still shows the running pid" \
        same "$(status_json | jq -r '.running.pid')" "$TPID"
    second_run_refused "[binary deleted] "
fi
stop_run INT

# What a session with a phone would have left behind: the interfaces and the service, first.
plant_leftovers() {
    local set
    set=$(current_set)
    sudo -n ifconfig feth7070 create && sudo -n ifconfig feth7071 create || return 1
    prefs d.init "d.add UserDefinedName \"$SERVICE\"" "set /NetworkServices/$ID" \
        d.init 'd.add DeviceName feth7070' 'd.add Hardware Ethernet' 'd.add Type Ethernet' \
        "set /NetworkServices/$ID/Interface" \
        d.init 'd.add ConfigMethod DHCP' "set /NetworkServices/$ID/IPv4" \
        "set $set/Network/Service/$ID /NetworkServices/$ID" \
        d.init "get $set/Network/Global/IPv4" "d.add ServiceOrder * $ID $ORIG_ORDER" \
        "set $set/Network/Global/IPv4" commit apply >"$WORK/plant.log"
    services | grep -q -x "$ID"
}
cleaned() { ! has_feth && [ -z "$(ours)" ] && [ ! -e "$STATE" ]; }

section "kill -9 of a foreground run"
if start_run kill; then
    check "leftovers planted" plant_leftovers
    sudo -n kill -9 "$TPID"
    wait_for "crash guard removes service, interfaces and status file" 20 cleaned
    wait_for "crash guard exits" 10 no_procs "$WORK"
    check "service order is restored" same "$(order)" "$ORIG_ORDER"
    check "status shows nothing running" jqs '.running == null'
    wait "$SUDO_PID" 2>/dev/null
fi

# ---- background service ------------------------------------------------------------------

daemon_waiting() {
    local p
    p=$(daemon_pid)
    [ -n "$p" ] && jqs ".running.pid == $p and .running.phase == \"waiting\" and .daemon_pid == $p"
}
prefs_has_link() { prefs "list $(current_set)/Network/Service" | grep -q -F "$ID"; }

# The checks every successful install must pass; $1 is our place in the service order.
installed() {
    local want
    check "job is loaded" loaded
    wait_for "daemon is waiting for a phone" 30 daemon_waiting
    check "plist passes plutil -lint" plutil -lint -s "$PLIST"
    check "plist is root:wheel 644" same "$(stat -f '%Su:%Sg %Lp' "$PLIST")" "root:wheel 644"
    check "binary is root:wheel 755" same "$(stat -f '%Su:%Sg %Lp' "$BIN")" "root:wheel 755"
    check "binary has no access list" same "$(ls -le "$BIN" | grep -c '^ *[0-9]*:')" 0
    check "binary is a copy of the source" cmp -s "$T" "$BIN"
    check "no temp file is left" test ! -e "$BIN.new"
    check "network service exists once" same "$(services | grep -c -x "$ID")" 1
    check "it is linked into the network location" prefs_has_link
    check "other services are all still there" \
        same "$(services | grep -v -x "$ID")" "$ORIG_SERVICES"
    if [ "$1" = first ]; then
        want="$ID $ORIG_ORDER"
    else
        # With no order to begin with, a fallback service is not listed at all.
        want=${ORIG_ORDER:+"$ORIG_ORDER$ID "}
    fi
    check "service order: ours $1, the others as before" same "$(order)" "$want"
}

install() {
    local rc
    sudo -n "$T" install "$@" >"$WORK/install.log" 2>&1
    rc=$?
    [ $rc -eq 0 ] || sed 's/^/      | /' "$WORK/install.log"
    check "install ${*:+$* }exits 0" same $rc 0
}

section "install from a user-owned, world-writable file"
# An access list on the source must not survive the copy either.
check "access list added to the source" chmod +a "everyone allow write" "$T"
install
installed first
check "job runs the installed binary" same \
    "$(plutil -extract ProgramArguments.0 raw -o - "$PLIST")" "$BIN"

old=
restarted() {
    local p
    p=$(daemon_pid)
    [ -n "$p" ] && [ "$p" != "$old" ]
}

section "kill -9 of the daemon"
old=$(daemon_pid)
if [ -n "$old" ]; then
    before=$(order)
    sudo -n kill -9 "$old"
    wait_for "launchd restarts it" 30 restarted
    wait_for "the new daemon is waiting" 30 daemon_waiting
    wait_for "the old crash guard exits" 10 no_procs "__guard $old"
    check "network service survives" same "$(services | grep -c -x "$ID")" 1
    check "service order survives" same "$(order)" "$before"
else
    fail "no daemon to kill"
fi

section "install over a running install"
old=$(daemon_pid)
install --no-primary
installed last
check "daemon was replaced" restarted
check "plist carries the new flag" grep -q -F -- '<string>--no-primary</string>' "$PLIST"

section "install after launchctl disable"
check "bootout" sudo -n launchctl bootout "system/$LABEL"
wait_for "job is unloaded" 15 not loaded
check "disable" sudo -n launchctl disable "system/$LABEL"
install
installed first

section "uninstall --purge"
sudo -n "$BIN" uninstall --purge >"$WORK/uninstall.log" 2>&1
check "uninstall exits 0" same $? 0
check "job is gone" not loaded
for f in "$PLIST" "$BIN" "$BIN.new" "$LOG" "$LOG.1"; do
    check "$f is gone" test ! -e "$f"
done
wait_for "no process is left" 10 no_procs "$BIN"
wait_for "status file is removed" 5 test ! -e "$STATE"
check "network service is gone from everywhere" same "$(ours)" ""
check "no feth interface is left" not has_feth
check "other services are all still there" same "$(services)" "$ORIG_SERVICES"
check "service order is exactly the original" same "$(order)" "$ORIG_ORDER"
check "status reports not installed" jqs '.service_installed == false and .running == null'

section "result"
if [ $FAILS -eq 0 ]; then
    echo "all checks passed in ${SECONDS}s"
else
    echo "$FAILS check(s) FAILED after ${SECONDS}s"
    exit 1
fi
