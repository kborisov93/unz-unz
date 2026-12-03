@echo off
rem Double-click to start unz-unz. The first start installs what it needs (a few minutes).
title unz-unz
cd /d "%~dp0"
set "PATH=%USERPROFILE%\.local\bin;%PATH%"
where uv >nul 2>nul
if errorlevel 1 (
  echo Installing uv, which sets up Python for unz-unz...
  powershell -NoProfile -ExecutionPolicy ByPass -Command "irm https://astral.sh/uv/install.ps1 | iex"
)
where uv >nul 2>nul
if errorlevel 1 (
  echo Could not install uv. See https://docs.astral.sh/uv/ and try again.
  pause
  exit /b 1
)
uv run unz start
echo.
echo unz-unz has stopped.
pause
