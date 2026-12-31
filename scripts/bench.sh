#!/bin/zsh
# Measures the running tether's efficiency: CPU time per megabyte actually carried.
#
# Usage:  scripts/bench.sh [label] [bytes] [runs]
#   label  free text printed in the header            (default: "bench")
#   bytes  size of the test download that generates load (default: 30000000)
#   runs   downloads to measure; the median is the result (default: 3)
#
# Requirements: a connected, online tether (`usb-android-tethering status` says "online").
# No root needed.
#
# Methodology: the daemon's PID comes from the status file; CPU time from `ps`; bytes carried come from the tether's own counters
# (`status --json`, rx+tx). Both are sampled right after the status file refreshes, so they
# cover the same interval, and background traffic (other apps, VPN) is counted on both
# sides instead of skewing the ratio. Throughput depends on the mobile network, so compare
# "CPU per MB carried" between builds rather than raw speed.
set -euo pipefail
zmodload zsh/datetime   # EPOCHREALTIME: `date +%N` is not available on every macOS
export LC_ALL=C         # a comma decimal separator would break the arithmetic

label=${1:-bench}
bytes=${2:-30000000}
runs=${3:-3}
[[ $bytes == <1-> && $runs == <1-> ]] || { print -u2 "bytes and runs must be positive integers"; exit 2 }
status_file=/var/run/usb-android-tethering.json

command -v python3 >/dev/null || { print -u2 "python3 is required"; exit 1; }
# The status file names the daemon; matching process names could pick its `sudo` wrapper.
pid=$(python3 -I -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["pid"] if s["phase"]=="online" else "")' \
  "$status_file" 2>/dev/null) || pid=""
# `ps`, not `kill -0`, which fails on a root process. The name check catches a reused PID.
comm=""
if [[ -n "$pid" ]]; then comm=$(ps -o comm= -p "$pid") || comm=""; fi
if [[ "${comm:t}" != usb-android-tether* ]]; then
  print -u2 "no online usb-android-tethering instance found"
  exit 1
fi

cpu_seconds() {
  # [[dd-]hh:]mm:ss, with a fraction on macOS
  ps -o time= -p "$pid" |
    awk -F'[-:]' '{ s = $NF; if (NF > 1) s += 60 * $(NF-1); if (NF > 2) s += 3600 * $(NF-2); if (NF > 3) s += 86400 * $(NF-3); print s }'
}
carried_bytes() {
  python3 -I -c 'import json,sys; t=json.load(open(sys.argv[1]))["traffic"]; print(t["rx_bytes"]+t["tx_bytes"])' "$status_file"
}
# Wait for the next status refresh (at most every 5 s), then sample CPU and counters together.
sample() {
  local m0 c b; m0=$(stat -f %m "$status_file")
  for _ in {1..70}; do [[ $(stat -f %m "$status_file") != "$m0" ]] && break; sleep 0.1; done
  c=$(cpu_seconds) && b=$(carried_bytes) || { print -u2 "the tether stopped or went offline"; return 1 }
  print "$c $b $EPOCHREALTIME"
}

print "== $label (pid $pid)"
top -l 2 -s 10 -pid "$pid" -stats pid,cpu,idlew | tail -1 |
  awk '{ printf "background (10 s): cpu %s%%  idle wakeups %s\n", $2, $3 }'

median() {
  print -l "$@" | sort -n |
    awk '{ v[NR] = $1 } END { printf "%.2f", (v[int((NR + 1) / 2)] + v[int(NR / 2) + 1]) / 2 }'
}

speeds=() cpus=() costs=()
for run in {1..$runs}; do
  s0=$(sample) || exit 1
  read c0 b0 t0 <<< "$s0"
  # -f: an HTTP error page must not pass for the test download.
  if ! curl -fsS -m 180 -o /dev/null "https://speed.cloudflare.com/__down?bytes=${bytes}"; then
    print -u2 "test download failed; check connectivity and re-run"
    exit 1
  fi
  s1=$(sample) || exit 1
  read c1 b1 t1 <<< "$s1"
  if (( b1 - b0 < bytes )); then
    print -u2 "the tether carried less than the download; is another network the default?"
    exit 1
  fi
  read speed cpu cost <<< "$(awk -v c="$((c1 - c0))" -v b="$((b1 - b0))" -v w="$((t1 - t0))" \
    'BEGIN { printf "%.2f %.2f %.2f", b / 1e6 / w, 100 * c / w, 1000 * c / (b / 1e6) }')"
  print "run $run/$runs:  $speed MB/s  cpu $cpu% of one core  $cost ms CPU per MB"
  speeds+=$speed cpus+=$cpu costs+=$cost
done

print "median speed:      $(median $speeds) MB/s"
print "median cpu:        $(median $cpus)% of one core"
print "median cpu per MB: $(median $costs) ms"
ps -o rss= -p "$pid" | awk '{ printf "memory (RSS):      %.1f MB\n", $1 / 1024 }'
