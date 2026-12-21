@echo off
rem Native Rust panel (victory-policy), with classic fallback when not built.
if exist "%~dp0target\release\victory-launcher.exe" (
  start "" "%~dp0target\release\victory-launcher.exe"
  exit /b
)
start "" powershell -NoProfile -ExecutionPolicy Bypass -STA -WindowStyle Hidden -File "%~dp0scripts\panel.ps1"
