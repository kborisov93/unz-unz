@echo off
rem Double-click to start unz-unz. The first start builds it (several minutes).
title unz-unz
cd /d "%~dp0"
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul
if errorlevel 1 (
  echo unz-unz is built with Rust, which is not installed yet.
  echo Install it from https://rustup.rs and accept the Visual Studio build tools it offers,
  echo then double-click this file again.
  start "" https://rustup.rs
  pause
  exit /b 1
)
rem The Rekordbox export reads encrypted databases with SQLCipher, whose OpenSSL is
rem built from source on the first build; OpenSSL's build scripts need Perl.
where perl >nul 2>nul
if errorlevel 1 (
  echo The first build needs Perl, which is not installed yet.
  echo Install Strawberry Perl from https://strawberryperl.com ^(the default options are fine^),
  echo then double-click this file again.
  start "" https://strawberryperl.com
  pause
  exit /b 1
)
echo Building unz-unz (only slow the first time)...
cargo build --release -p unz-app
if errorlevel 1 (
  echo The build failed; see the messages above.
  pause
  exit /b 1
)
start "" "target\release\unz-unz.exe"
