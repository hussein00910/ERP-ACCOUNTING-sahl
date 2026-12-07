@echo off
setlocal
chcp 65001 >nul
cd /d "%~dp0"
title Sahl ERP Server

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
"%PGBIN%\psql.exe" -h 127.0.0.1 -U postgres -tAc "SELECT 1 FROM pg_database WHERE datname='erp'" | findstr 1 >nul
if errorlevel 1 "%PGBIN%\createdb.exe" -h 127.0.0.1 -U postgres erp

set "DATABASE_URL=postgres://postgres:%PGPASSWORD%@127.0.0.1:5432/erp"

rem ---- The "admin" user is created once, on the first run ----
echo.
echo First run only: choose the password of the "admin" user
echo (at least 12 characters). You will log in with it.
echo If you already did this before, just press Enter.
set "ADMIN_PASSWORD="
set /p ADMIN_PASSWORD=Admin password: 
echo.
echo Starting the server on http://127.0.0.1:8080 ... keep this window open.
echo.

erp-server.exe
echo.
echo The server stopped. Read the message above.
echo If the PostgreSQL password was wrong, delete config.bat and run this file again.
pause
