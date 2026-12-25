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

# built for WebAssembly, where the linker is installed
if command -v wasm-ld >/dev/null 2>&1; then
    for program in julia loading threads; do
        run "$work/book/17-wasm" "17-wasm/$program -- build" pass "$rhom" build "$program.rhom"
    done
    if command -v wasmtime >/dev/null 2>&1; then
        run "$work/book/17-wasm" "17-wasm/julia.wasm" pass wasmtime --dir=. julia.wasm 0.285 0.01
        run "$work/book/17-wasm" "17-wasm/threads.wasm" fail wasmtime threads.wasm
    fi
fi
# built for this machine, where there is a C compiler to link
if command -v cc >/dev/null 2>&1; then
    run "$work/book/17-wasm" "17-wasm/julia -- build --native" pass "$rhom" build --native julia.rhom
    run "$work/book/17-wasm" "17-wasm/julia" pass ./julia 0.285 0.01
    run "$work/book/17-wasm" "17-wasm/threads -- build --native" pass "$rhom" build --native threads.rhom
    run "$work/book/17-wasm" "17-wasm/threads" pass ./threads
    run "$work/book/12-threads" "12-threads/rows -- build --native" pass "$rhom" build --native rows.rhom
    run "$work/book/12-threads" "12-threads/rows" pass ./rows
    run "$work/book/13-c" "13-c/sort -- build --native" pass "$rhom" build --native sort.rhom
    run "$work/book/13-c" "13-c/sort" pass ./sort
    for program in sorts sorts2; do
        run "$work/book/18-native" "18-native/$program -- build --native" pass "$rhom" build --native "$program.rhom"
    done
    run "$work/book/18-native" "18-native/sorts" fail ./sorts
    run "$work/book/18-native" "18-native/sorts2" pass ./sorts2
    run "$work/book/16-project/flock" "16-project/flock -- build --native" pass "$rhom" build --native
    run "$work/book/16-project/flock" "16-project/flock -- built, picture" pass ./flock picture
fi

echo "$ran programs run, $failed failed, $skipped left out (they open a window or never end)"
[ "$failed" = 0 ]
