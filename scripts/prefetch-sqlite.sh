#!/usr/bin/env bash
# Populate Linux's shared file cache before or during a read-only SQLite scan.
# Ranges are half-open MiB intervals from the current file layout. Omit them
# for a whole file that fits in available RAM. No SQL or checkpoint writes.
set -euo pipefail
export LC_ALL=C
usage() {
    echo 'Usage: prefetch-sqlite.sh FILE READERS [START_MiB:END_MiB ...]' >&2
    exit 2
}
(( $# >= 2 )) || usage
[[ -f $1 && -r $1 && $2 =~ ^[1-9][0-9]?$ ]] || usage
readers=$2
(( readers <= 64 )) || usage
# Pin the opened inode so an atomic publication cannot redirect a worker.
exec 3< "$1"
shift 2
identity() { stat -Lc '%d:%i:%s:%y:%z' /proc/self/fd/3; }
before=$(identity)
size=$(stat -Lc %s /proc/self/fd/3)
(( size > 0 )) || usage
limit=$(( (size + 1048575) / 1048576 ))
if (( $# == 0 )); then set -- "0:$limit"; fi
for range in "$@"; do
    [[ $range =~ ^(0|[1-9][0-9]{0,11}):(0|[1-9][0-9]{0,11})$ ]] || usage
    (( ${range%:*} < ${range#*:} && ${range#*:} <= limit )) || usage
done
for range in "$@"; do
    start=${range%:*}
    end=${range#*:}
    printf 'Reading MiB [%d, %d) with up to %d readers\n' "$start" "$end" "$readers"
    # Separate file descriptions keep the seek positions independent.
    seq "$start" 8 "$((end - 1))" | xargs -P "$readers" -n 1 bash -c '
        count=$(( $1 - $2 ))
        if (( count > 8 )); then count=8; fi
        dd if=/proc/self/fd/3 of=/dev/null iflag=fullblock bs=1M skip="$2" count="$count" status=none || exit 255
    ' reader "$end"
    [[ $(identity) == "$before" ]] || { echo "Input changed during read" >&2; exit 1; }
done
