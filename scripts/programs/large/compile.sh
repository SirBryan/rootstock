# Compiles packages of some thousand lines each with an optimizing compiler, as many at a time as asked for, and says what came out.
# What comes out doesn't say in which directory it was made, as the compiler would have it. Started as `busybox sh src/compile.sh [JOBS]`, in
# the directory with the programs of one CPU or of several.
for programs in programs x86_64 aarch64; do
  "$programs/busybox" true 2>/dev/null && break
done
at=$("$programs/busybox" mktemp -d /tmp/large.XXXXXX) || exit 1
export GOOS=linux GOARCH=arm64
started=0
for package in src/*/package; do
  from=${package%/package}
  name=${from#src/}
  read -r path < "$package"
  "$programs/compile" -o "$at/$name.a" -p "$path" -std -complete -c 1 -trimpath "$PWD=>" -importcfg src/importcfg -pack "$from"/*.go &
  started=$((started + 1))
  [ $((started % ${1:-1})) = 0 ] && wait
done
wait
busybox=$PWD/$programs/busybox
cd "$at" && "$busybox" sha256sum ./*.a && "$busybox" rm -rf "$at"
