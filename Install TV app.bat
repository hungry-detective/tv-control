@echo off
rem Installs (or updates) the TV Control helper app on an Android TV over network debugging.
rem TV Control.exe does this by itself when needed; this is only for doing it by hand.
cd /d "%~dp0"
set /p TV=TV IP address (Settings - Network on the TV): 
scrcpy\adb.exe connect %TV%
scrcpy\adb.exe -s %TV%:5555 install -r tv-mirror.apk || scrcpy\adb.exe -s %TV% install -r tv-mirror.apk
pause
