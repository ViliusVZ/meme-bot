@echo off
rem Run a command at below-normal priority (children inherit it): lowprio cargo build --release
rem The command's exit code comes back out (start /wait sets ERRORLEVEL; the batch file must pass it on).
start "" /belownormal /b /wait %*
exit /b %ERRORLEVEL%
