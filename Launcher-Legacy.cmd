@echo off
rem Classic WPF launcher, retained for advanced installation and configuration.
start "" powershell -NoProfile -ExecutionPolicy Bypass -STA -WindowStyle Hidden -File "%~dp0scripts\panel.ps1"
