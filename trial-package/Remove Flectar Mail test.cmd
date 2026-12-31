@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0remove.ps1"
if not "%1"=="/quiet" pause
