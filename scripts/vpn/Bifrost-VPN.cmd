@echo off
"%~dp0bifrost.exe" vpn open
if errorlevel 1 pause
