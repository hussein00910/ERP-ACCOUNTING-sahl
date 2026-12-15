@echo off
setlocal
rem No "chcp 65001": under it "set /p" reads nothing from redirected input.
cd /d "%~dp0"
title Sahl ERP Server

rem ---- The files must be extracted first, not run from inside the zip ----
if not exist "%~dp0erp-server.exe" (
  echo erp-server.exe is not in this folder: %~dp0
  echo Extract ALL files from the zip into one folder first, for example
  echo C:\SahlERP\server, then run start-server.bat from that folder.
  pause
  exit /b 1
)

rem ---- Find PostgreSQL (installed from postgresql.org) ----
set "PGBIN="
for /d %%D in ("%ProgramFiles%\PostgreSQL\*") do if exist "%%D\bin\createdb.exe" set "PGBIN=%%D\bin"
if not defined PGBIN (
  echo PostgreSQL was not found in "%ProgramFiles%\PostgreSQL".
  echo Install PostgreSQL first: see README-ar.txt, step 1.
  pause
  exit /b 1
)
rem pg_dump and pg_restore are used by backups.
set "PATH=%PGBIN%;%PATH%"

rem ---- First run: remember the PostgreSQL password ----
if exist config.bat goto haveconfig
echo ==================================================
echo   Sahl ERP server - first-time setup
echo ==================================================
echo Type the password you chose for the "postgres" user
echo when you installed PostgreSQL (letters and digits only).
set /p PGPASSWORD=PostgreSQL password: 
> config.bat echo set PGPASSWORD=%PGPASSWORD%
:haveconfig
call config.bat

rem ---- Create the "erp" database if it does not exist yet ----
rem -w: never stop to ask for a password; a wrong one is reported instead.
"%PGBIN%\psql.exe" -w -h 127.0.0.1 -U postgres -d postgres -tAc "SELECT 1 FROM pg_database WHERE datname='erp'" > "%TEMP%\sahl-erp-db.txt"
if errorlevel 1 (
  echo.
  echo Could not connect to PostgreSQL. Is it installed and running, and is the password right?
  echo Run this file again to type the PostgreSQL password again.
  del config.bat >nul 2>&1
  pause
  exit /b 1
)
findstr 1 "%TEMP%\sahl-erp-db.txt" >nul
if errorlevel 1 "%PGBIN%\createdb.exe" -w -h 127.0.0.1 -U postgres erp

set "DATABASE_URL=postgres://postgres:%PGPASSWORD%@127.0.0.1:5432/erp"

rem ---- The "admin" user is created once, on the first run ----
echo.
echo First run only: choose the password of the "admin" user
echo (at least 12 characters). You will log in with it.
echo If you already did this before, just press Enter.
:askadmin
set "ADMIN_PASSWORD="
set /p ADMIN_PASSWORD=Admin password: 
if not defined ADMIN_PASSWORD goto adminok
rem Delayed expansion reads the value after parsing, so symbols in it stay plain text.
setlocal EnableDelayedExpansion
set "PW_SHORT="
if "!ADMIN_PASSWORD:~11,1!"=="" set "PW_SHORT=1"
endlocal & set "PW_SHORT=%PW_SHORT%"
if defined PW_SHORT (
  echo Too short: the admin password needs at least 12 characters. Try again.
  goto askadmin
)
:adminok
echo.
echo Starting the server on http://127.0.0.1:8080 ... keep this window open.
echo.

erp-server.exe
echo.
echo The server stopped. Read the message above.
echo If the PostgreSQL password was wrong, delete config.bat and run this file again.
pause
