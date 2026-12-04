@echo off
rem Run a command at below-normal priority (children inherit it): lowprio cargo build --release
start "" /belownormal /b /wait %*
