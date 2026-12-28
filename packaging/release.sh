#!/bin/sh
# Builds the Windows zip and the Linux tarball into dist/, on Linux.
# Needs the x86_64-pc-windows-gnu Rust target, mingw-w64 and zip.

set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
win=dist/DailyBrief
linux=dist/dailybrief-$version-linux-x86_64
rm -rf "$win" "$linux"
mkdir -p "$win" "$linux"

cargo build --release --locked --target x86_64-pc-windows-gnu --features windowless
cp target/x86_64-pc-windows-gnu/release/dailybrief.exe "$win/DailyBrief.exe"
cp target/x86_64-pc-windows-gnu/release/dailybriefw.exe "$win/DailyBriefw.exe"
cp config.example.json README.md packaging/windows/READ-ME-FIRST.txt "$win"
(cd dist && rm -f "DailyBrief-$version-windows.zip" && zip -qr "DailyBrief-$version-windows.zip" DailyBrief)

cargo build --release --locked
cp target/release/dailybrief config.example.json README.md \
  packaging/arch/dailybrief.service packaging/arch/dailybrief.timer \
  packaging/arch/dailybrief.desktop "$linux"
tar -C dist --owner=0 --group=0 -czf "dist/dailybrief-$version-linux-x86_64.tar.gz" "$(basename "$linux")"

ls -l dist
