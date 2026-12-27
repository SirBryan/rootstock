#!/bin/sh
# Makes DIR for `cargo xtask speed --whole scripts/programs/loads-large DIR`: Go's compiler for both CPUs, and packages of its standard
# library to compile, with what they import. The compiler is one static program of 35 MB with threads and a heap of
# its own, and makes the same files on every CPU. On an x86-64 Linux with curl and tar; PROGRAMS is what `cargo xtask programs make`
# made, for its shell: `sh scripts/programs/large.sh DIR PROGRAMS`.
set -eu
version=1.27.5
amd64=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91
arm64=6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb
# Of Go alone, without assembly.
packages="go/types net/http encoding/json text/template go/parser regexp/syntax html/template archive/tar encoding/xml go/printer"

mkdir -p "$1"
to=$(cd "$1" && pwd)
from=$(cd "$(dirname "$0")" && pwd)
at=$(mktemp -d)
trap 'chmod -R u+w "$at"; rm -rf "$at"' EXIT
for cpu in amd64 arm64; do
  eval "sum=\$$cpu"
  curl -fsSL -o "$at/$cpu.tar.gz" "https://go.dev/dl/go$version.linux-$cpu.tar.gz"
  echo "$sum  $at/$cpu.tar.gz" | sha256sum -c -
  mkdir "$at/$cpu"
  tar -xzf "$at/$cpu.tar.gz" -C "$at/$cpu"
done

rm -rf "$to/src" "$to/x86_64" "$to/aarch64"
mkdir -p "$to/src/imports" "$to/x86_64" "$to/aarch64" "$to/cc" "$to/python"
: > "$to/text"
cp "$from/large/compile.sh" "$to/src/"
cp "$2/x86_64/busybox" "$to/x86_64/"
cp "$2/aarch64/busybox" "$to/aarch64/"

# What is compiled is for one CPU, whichever compiler does it.
export GOROOT="$at/amd64/go" GOPATH="$at/path" GOCACHE="$at/cache" GOFLAGS=-trimpath GOTOOLCHAIN=local GOPROXY=off
export GOOS=linux GOARCH=arm64 CGO_ENABLED=0
go="$GOROOT/bin/go"
for cpu in amd64 arm64; do
  # The newer releases have few tools ready made.
  (cd "$GOROOT/src/cmd" && GOARCH=$cpu "$go" build -o "$at/compile-$cpu" cmd/compile)
done
cp "$at/compile-amd64" "$to/x86_64/compile"
cp "$at/compile-arm64" "$to/aarch64/compile"
for package in $packages; do
  name=$(echo "$package" | tr / -)
  mkdir -p "$to/src/$name"
  files=$("$go" list -f '{{join .GoFiles " "}}' "$package")
  (cd "$GOROOT/src/$package" && cp $files "$to/src/$name/")
  echo "$package" > "$to/src/$name/package"
  "$go" list -export -deps -f '{{if .Export}}{{.ImportPath}} {{.Export}}{{end}}' "$package" >> "$at/imports"
  "$go" list -f '{{range $as, $is := .ImportMap}}importmap {{$as}}={{$is}}
{{end}}' "$package" >> "$at/maps"
done
sort -u "$at/imports" | while read -r package file; do
  name=$(echo "$package" | tr / -).a
  cp "$file" "$to/src/imports/$name"
  echo "packagefile $package=src/imports/$name"
done > "$to/src/importcfg"
sort -u "$at/maps" | grep . >> "$to/src/importcfg" || true
