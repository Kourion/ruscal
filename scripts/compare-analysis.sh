#!/usr/bin/env bash
# Checks that two ruscal builds analyse projects the same, and times both.
#
#   scripts/compare-analysis.sh OLD_BINARY NEW_BINARY PROJECT[=LANGUAGES]...
#
# Each binary writes its whole first analysis of each project with the hidden
# --dump-model flag: every module, function, call, slot, flow, indirect call
# site, library, library call, include and diagnostic, after all filtering.
# The two files must be identical. LANGUAGES is what --language takes, for a
# folder that holds Python next to C++ or Rust, e.g. ../fmt=cpp.
#
# Prints one line per project and exits with 1 if any analysis differs.
set -uo pipefail

if [ $# -lt 3 ]; then
    echo "usage: $0 OLD_BINARY NEW_BINARY PROJECT[=LANGUAGES]..." >&2
    exit 2
fi
old=$1
new=$2
shift 2
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

# Seconds the command took; its output goes to $dir/log.
timed() {
    local start end
    start=$(date +%s.%N)
    "$@" 2>"$dir/log" >/dev/null || {
        echo "failed: $*" >&2
        tail -3 "$dir/log" >&2
        return 1
    }
    end=$(date +%s.%N)
    awk -v s="$start" -v e="$end" 'BEGIN { printf "%.2f", e - s }'
}

status=0
printf '%-24s %9s %9s %8s  %s\n' project old new speed-up result
for spec in "$@"; do
    project=${spec%%=*}
    languages=()
    [ "$spec" != "$project" ] && languages=(--language "${spec#*=}")
    name=$(basename "$project")
    old_seconds=$(timed "$old" "${languages[@]}" --dump-model "$dir/old" "$project") || { status=1; continue; }
    new_seconds=$(timed "$new" "${languages[@]}" --dump-model "$dir/new" "$project") || { status=1; continue; }
    if cmp -s "$dir/old" "$dir/new"; then
        result="identical ($(wc -l <"$dir/new") lines)"
    else
        result="DIFFERENT: diff $name.old $name.new"
        cp "$dir/old" "$name.old"
        cp "$dir/new" "$name.new"
        status=1
    fi
    speedup=$(awk -v o="$old_seconds" -v n="$new_seconds" 'BEGIN { printf "%.1fx", o / n }')
    printf '%-24s %8ss %8ss %8s  %s\n' "$name" "$old_seconds" "$new_seconds" "$speedup" "$result"
done
exit $status
