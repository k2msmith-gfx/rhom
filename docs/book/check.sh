#!/bin/sh
# Run every program of the book that needs no window, and say which fail.
#
#     docs/book/check.sh            from the top of the repository
#     RHOM=/path/to/rhom docs/book/check.sh
#
# The examples are copied to a temporary directory first, so the pictures
# and files they write do not land in the repository. A program is left
# out when the comment at its top has the word `window` or the words
# `runs until it is stopped`, and is expected to fail when it has the
# words `fails on purpose`. A file with no `fn main` is a module, not a program.

top=$(cd "$(dirname "$0")/../.." && pwd)
rhom=${RHOM:-$top/target/release/rhom}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R "$top/examples/book" "$work/book"

ran=0; failed=0; skipped=0
run() {     # run DIR LABEL EXPECT COMMAND...
    dir=$1; label=$2; expect=$3; shift 3
    ran=$((ran + 1))
    if (cd "$dir" && "$@" >"$work/out.txt" 2>&1 </dev/null); then got=pass; else got=fail; fi
    if [ "$got" != "$expect" ]; then
        failed=$((failed + 1))
        echo "FAILED  $label (expected to $expect)"
        sed 's/^/    /' "$work/out.txt" | head -12
    fi
}

for file in $(cd "$work/book" && find . -name '*.rhom' | sort); do
    file=${file#./}
    path="$work/book/$file"
    dir=$(dirname "$path")
    [ "$(basename "$file")" = package.rhom ] && continue
    # a file of a package is run through its package, below
    [ -f "$dir/package.rhom" ] && continue
    grep -q '^fn main' "$path" || continue
    head=$(sed -n '1,14p' "$path" | grep '^//' | sed 's|^// *||' | tr '\n' ' ')
    case "$head" in
        *window*|*"runs until it is stopped"*) skipped=$((skipped + 1)); continue ;;
    esac
    expect=pass
    case "$head" in *"fails on purpose"*) expect=fail ;; esac
    run "$dir" "$file" $expect "$rhom" "$(basename "$file")"
done

# packages
run "$work/book/10-modules" 10-modules/poster pass "$rhom" run poster
run "$work/book/16-project" "16-project/flock -- picture" pass "$rhom" run flock -- picture

echo "$ran programs run, $failed failed, $skipped left out (they open a window or never end)"
[ "$failed" = 0 ]
