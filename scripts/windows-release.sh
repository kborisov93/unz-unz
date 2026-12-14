#!/usr/bin/env bash
# Builds the Windows release zip on Linux/WSL: target/windows-release/unz-unz-<version>-windows-x64.zip
# and its .sha256; attach both to the GitHub release (the app's updater needs the two).
#
# - C code (SQLite/SQLCipher, OpenSSL) is compiled with llvm-mingw, downloaded once into
#   target/windows-release/llvm-mingw. Rust's matching target is x86_64-pc-windows-gnullvm.
# - GPUI's release build needs its shaders precompiled, which fxc.exe does on Windows. Under
#   WSL, scripts/hlslc.c does the same through Windows' own d3dcompiler_47.dll. Elsewhere, set
#   GPUI_SHADERS_DIR to a folder of .cso files from a Windows build.
set -euo pipefail
cd "$(dirname "$0")/.."
out=target/windows-release
mkdir -p "$out"
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
rustup target add x86_64-pc-windows-gnullvm

if [ ! -x "$out/llvm-mingw/bin/x86_64-w64-mingw32-clang" ]; then
  url=$(curl -fsSL https://api.github.com/repos/mstorsjo/llvm-mingw/releases/latest |
    grep -o 'https://[^"]*ucrt-ubuntu-[0-9.]*-x86_64.tar.xz' | head -1)
  mkdir -p "$out/llvm-mingw"
  curl -fsSL "$url" | tar -xJ -C "$out/llvm-mingw" --strip-components=1
fi
export PATH="$PWD/$out/llvm-mingw/bin:$PATH"

if [ -z "${GPUI_SHADERS_DIR:-}" ]; then
  hlsl=$(find ~/.cargo/registry/src -path '*gpui-pre-d3d11-*/src/shaders.hlsl' | sort | tail -1)
  x86_64-w64-mingw32-clang -O2 -o "$out/hlslc.exe" scripts/hlslc.c
  mkdir -p "$out/shaders"
  for module in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
    for stage in vertex:vs fragment:ps; do
      "$out/hlslc.exe" "$(wslpath -w "$hlsl")" "${module}_${stage%%:*}" "${stage##*:}_4_1" \
        "$(wslpath -w "$out/shaders")\\${module}_${stage##*:}.cso" 2>/dev/null
    done
  done
  export GPUI_SHADERS_DIR="$PWD/$out/shaders"
fi

export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
# marks this build as the downloadable one, which may replace itself (see unz_core::update)
export UNZ_RELEASE_BUILD=1
cargo build --release --target x86_64-pc-windows-gnullvm -p unz-app -p unz-cli

name="unz-unz-$version-windows-x64"
rm -rf "${out:?}/$name" "$out/$name.zip"
mkdir -p "$out/$name"
for exe in unz-unz.exe unz.exe; do
  llvm-strip -o "$out/$name/$exe" "target/x86_64-pc-windows-gnullvm/release/$exe"
done
cp config.example.toml LICENSE "$out/$name/"
sed "s/@VERSION@/$version/; s/\$/\r/" scripts/windows-readme.txt > "$out/$name/README.txt"
(cd "$out" && python3 -c "import shutil; shutil.make_archive('$name', 'zip', '.', '$name')")
# the updater checks downloads against this (upload both to the release)
(cd "$out" && sha256sum "$name.zip" > "$name.zip.sha256")
echo "$out/$name.zip"
echo "$out/$name.zip.sha256"
