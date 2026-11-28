@echo off
REM ===========================================================================
REM  Agent2API server-only build (Windows)
REM
REM  Usage:
REM    build-server.bat             build release exe + ui-islands if either changed
REM    build-server.bat --check     type-check only (cargo check, fast)
REM    build-server.bat --test      run server unit tests
REM    build-server.bat --fast      Rust build only, skip the frontend freshness scan
REM    build-server.bat --force     rebuild ui.js even if it looks up to date
REM    build-server.bat --nolock    pass through without --locked
REM    build-server.bat --help      show this text
REM
REM  --locked (the default) makes cargo refuse to touch Cargo.lock. That is what
REM  you want normally: it proves the build uses exactly the versions pinned in
REM  the repo. It fails with "the lock file needs to be updated" whenever a
REM  Cargo.toml dependency was edited without refreshing the lock. When you have
REM  deliberately bumped a dependency, run --nolock once to let cargo rewrite
REM  the lock, then commit Cargo.lock.
REM
REM  Why server only
REM  ---------------
REM  The local deployment is a headless server (panel served over HTTP); no
REM  desktop shell or installer is produced here. -p agent2api-server
REM  --bin agent2api-server keeps the tauri dependency tree out of the build.
REM
REM  What the (no flag) build does
REM  ----------------------------
REM    1. Preflight: refuse to start if agent2api-server.exe is running.
REM       Windows locks the target file, so cargo would compile everything
REM       and THEN fail with "failed to remove file ... 拒绝访问 (os error 5)".
REM    2. Frontend: npm run build in desktop-tauri\ui-islands when its
REM       sources are newer than the produced bundle (or --force).
REM    3. Rust: cargo build -p agent2api-server --bin agent2api-server
REM       --release. Cargo decides between Fresh and a relink.
REM
REM  IMPORTANT: the frontend bundle IS part of the Rust build
REM  --------------------------------------------------------
REM  desktop-tauri\ui\islands\ui.js and ui.css are pulled into the binary by
REM  include_str! in server\src\server\api\plugin_theme.rs. They are real
REM  cargo inputs, so:
REM    · rebuilding the frontend ALWAYS forces the server crate to relink
REM      (expected, not a bug -- the old bundle must be replaced);
REM    · the exe must be built AFTER the frontend, never before, or it
REM      bakes in the previous bundle. That is why step 2 precedes step 3.
REM    · with neither side changed, cargo prints "Fresh" and the exe
REM      timestamp does not move at all.
REM
REM  Cargo warnings are captured to a temp log and printed only on failure.
REM  Do NOT try to silence them via RUSTFLAGS (e.g. --cap-lints=allow):
REM  RUSTFLAGS is part of cargo's fingerprint, so changing it invalidates
REM  the entire dependency graph and forces a full rebuild -- which looks
REM  exactly like "nothing changed but the exe got recompiled".
REM
REM  Using the checks
REM  ----------------
REM    Rust edit, no frontend edit   -> step 2 skips, step 3 relinks.
REM    Frontend edit only            -> step 2 rebuilds, step 3 relinks
REM       (because of include_str!).
REM    Nothing changed               -> step 2 skips, step 3 says Fresh,
REM       exe untouched; exit code 0 so CI treats it as success.
REM
REM  --fast   skip the frontend scan/build (Rust only; exe keeps the bundle
REM           already on disk).
REM  --force  rebuild the frontend bundle even if it looks up to date.
REM  --check / --test keep their old meanings: cargo check / cargo test
REM  only, no artifact is produced by them either way.
REM
REM  Artifact
REM  --------
REM    target\release\agent2api-server.exe
REM  NOT desktop-tauri\src-tauri\target\release\. The workspace pins
REM  target-dir = "../../target" in desktop-tauri\src-tauri\.cargo\config.toml,
REM  which resolves to this repo root. start-plugin-server.ps1 launches
REM  from the same path, so keep the two in sync if either moves.
REM
REM  Run after building
REM  ------------------
REM    powershell -ExecutionPolicy Bypass -File .\start-plugin-server.ps1
REM
REM  Encoding contract: ASCII text, CRLF line endings, nothing else.
REM  cmd.exe mis-parses UTF-8 or GBK bytes in a batch file, and it also
REM  mis-parses LF-only line endings. Either one makes the parser choke on the
REM  first REM line, the window closes, and the failure is invisible. Do not
REM  put non-ASCII characters here and do not let an editor save it as LF.
REM ===========================================================================
setlocal EnableExtensions EnableDelayedExpansion

cd /d "%~dp0"

REM Capture the script name before any shift. shift moves %0 along with the
REM arguments, so a later %~nx0 would name whatever argument landed in slot 0
REM (e.g. "--check") instead of this file.
set "ME=%~nx0"

set "MANIFEST=desktop-tauri\src-tauri\Cargo.toml"
set "EXE=target\release\agent2api-server.exe"
set "PKG=-p agent2api-server"
set "BIN=--bin agent2api-server"
set "ISLANDS_DIR=desktop-tauri\ui-islands"
set "UIJS=desktop-tauri\ui\islands\ui.js"

REM A double-clicked batch runs in a console that closes as soon as the script
REM ends, so a failure flashes past unseen. The invoking command line contains
REM this script's own name in that case, so pause at the end to keep it visible.
REM Launched from an existing console the name is not there and nothing pauses.
REM
REM Pure-batch substring test on purpose: shelling out to find.exe would be
REM resolved against the caller's PATH, where a POSIX find earlier in PATH
REM takes /i as a path and fails.
set "DO_PAUSE=0"
set "_CMD=!cmdcmdline!"
if not "!_CMD:%ME%=!"=="!_CMD!" set "DO_PAUSE=1"
REM Automation escape hatch, e.g. CI or a wrapper script.
if defined AGENT2API_NO_PAUSE set "DO_PAUSE=0"

set "MODE="
set "NOLOCK="
set "FAST="
set "FORCE_UI="
REM Cargo's own chatter (warnings, "Compiling ...") is captured into a log
REM and only printed when the command FAILS. Success prints one line so the
REM evidence stays readable.
REM
REM Do NOT silence warnings with RUSTFLAGS=--cap-lints=allow: RUSTFLAGS is
REM part of cargo's fingerprint, so ANY change to it invalidates the whole
REM dependency graph and forces a full rebuild -- which is exactly the
REM "nothing changed but the exe got relinked" symptom this script is
REM supposed to explain, not cause.
set "CARGO_LOG=%TEMP%\agent2api-build-%RANDOM%%RANDOM%.log"
set "PREFLIGHT_LOG=%TEMP%\agent2api-preflight-%RANDOM%%RANDOM%.log"

:parse
REM Whitespace-only arguments are ignored, not rejected. Explorer launches a
REM double-clicked .bat as: cmd /c ""C:\path\build-server.bat" " -- note the
REM trailing quoted space. cmd hands that to the script as a real first
REM argument whose value is a single space, which fails the =="" test, hits
REM the unknown-argument branch, and closes the window with exit code 2. Trim
REM surrounding spaces first and treat an empty result as "no argument".
set "_A=%~1"
if "%~1"=="" goto parse_done
if "!_A: =!"=="" shift & goto parse
if /i "%~1"=="--check"  goto arg_check
if /i "%~1"=="--test"   goto arg_test
if /i "%~1"=="--nolock" goto arg_nolock
if /i "%~1"=="--unlock" goto arg_nolock
if /i "%~1"=="--fast"   goto arg_fast
if /i "%~1"=="--force"  goto arg_force
if /i "%~1"=="--help"   goto mode_help
if /i "%~1"=="-h"       goto mode_help
if /i "%~1"=="/?"       goto mode_help
echo [ERROR] Unknown argument: [%~1]
goto usage

:arg_check
if defined MODE goto arg_conflict
set "MODE=check"
shift
goto parse

:arg_test
if defined MODE goto arg_conflict
set "MODE=test"
shift
goto parse

:arg_nolock
set "NOLOCK=1"
shift
goto parse

:arg_fast
set "FAST=1"
shift
goto parse

:arg_force
set "FORCE_UI=1"
shift
goto parse

:arg_conflict
echo [ERROR] Only one mode per run: got %~1 after --%MODE%
goto usage

:mode_help
set "MODE=help"
set "RC=0"
goto usage

:parse_done
if not defined MODE set "MODE=build"
set "LOCKARG=--locked"
if defined NOLOCK (
    set "LOCKARG="
    echo [WARN] --locked disabled for this run: cargo may rewrite Cargo.lock.
    echo        Commit the refreshed lock file when a dependency bump is intended.
    echo.
)
if "%MODE%"=="check" goto check
if "%MODE%"=="test"  goto test
goto build

:usage
echo Usage: %ME% [--check ^| --test] [--fast] [--force] [--nolock] [--help]
echo.
echo   (no flag)  verify, rebuild ui-islands if changed, then build the release exe
echo   --check    type-check only, no codegen
echo   --test     run server unit tests
echo   --fast     skip the frontend scan/build (exe keeps the bundle on disk)
echo   --force    rebuild ui.js even if it looks up to date
echo   --nolock   do not pass --locked to cargo
echo   --help     show this text
echo.
echo Note: ui.js / ui.css are include_str! inputs of the server crate, so a
echo frontend rebuild always relinks the exe. That is expected.
if not defined RC set "RC=2"
goto done

:check
echo [1/1] cargo check %PKG% %LOCKARG%
cargo check --manifest-path "%MANIFEST%" %PKG% %LOCKARG% > "%CARGO_LOG%" 2>&1
if errorlevel 1 (
  echo [ERROR] cargo check failed. Output:
  type "%CARGO_LOG%"
  goto fail
)
for /f "tokens=*" %%L in ('findstr /c:"Finished " "%CARGO_LOG%"') do echo     %%L
echo.
echo Check passed.
set "RC=0"
goto done

:test
echo [1/1] cargo test %PKG% %LOCKARG%
cargo test --manifest-path "%MANIFEST%" %PKG% --lib %LOCKARG% > "%CARGO_LOG%" 2>&1
if errorlevel 1 (
  echo [ERROR] cargo test failed. Output:
  type "%CARGO_LOG%"
  goto fail
)
findstr /c:"test result:" "%CARGO_LOG%"
for /f "tokens=*" %%L in ('findstr /c:"Finished " "%CARGO_LOG%"') do echo     %%L
echo.
echo Tests passed.
set "RC=0"
goto done

:build
REM ── Step order is load-bearing ─────────────────────────────────────
REM desktop-tauri\ui\islands\ui.js and ui.css are NOT served from disk in
REM the release binary: server\src\server\api\plugin_theme.rs pulls them in
REM with include_str!, so they are REAL Rust inputs. Consequence: building
REM the frontend invalidates the server crate and forces a relink, and
REM building the exe first would bake in the OLD bundle. Frontend must run
REM before cargo, always.
echo [0/3] Current artifacts:
set "EXE_BEFORE="
if exist "%EXE%" (
  for /f "delims=" %%F in ("%EXE%") do set "EXE_BEFORE=%%~tF"
  for /f "delims=" %%F in ("%EXE%") do echo     exe     %%~tF  ^(%%~zF bytes^)  %%F
) else (
  echo     exe     MISSING  %EXE%
)
set "UIJS_BEFORE="
if exist "%UIJS%" (
  for /f "delims=" %%F in ("%UIJS%") do set "UIJS_BEFORE=%%~tF"
)
if exist "%UIJS%" (
  for /f "delims=" %%F in ("%UIJS%") do echo     ui.js   %%~tF  ^(%%~zF bytes^)  %%F
) else (
  echo     ui.js   MISSING  %UIJS%
)

REM A running instance locks the exe on Windows: cargo then fails with
REM "failed to remove file ... access denied (os error 5)" AFTER compiling
REM everything, which reads like a build bug. Detect it up front.
REM
REM Absolute paths on purpose: when this script is invoked from a shell
REM whose PATH contains a POSIX find (Git Bash), a bare "find" resolves to
REM that one and chokes on /i. Same reason the header avoids find.exe.
echo.
echo [1/3] Preflight (the exe must not be in use):
"%SystemRoot%\System32\tasklist.exe" /FI "IMAGENAME eq agent2api-server.exe" /NH > "%PREFLIGHT_LOG%" 2>nul
"%SystemRoot%\System32\findstr.exe" /i /c:"agent2api-server.exe" "%PREFLIGHT_LOG%" >nul
if errorlevel 1 goto preflight_ok
echo     agent2api-server.exe is RUNNING: it holds a lock on the target file.
echo     Stop it first (close its console window / stop the service), then re-run.
echo     Target: %EXE%
set "RC=1"
goto done

:preflight_ok
echo     ok: no agent2api-server.exe process, the exe can be replaced.

echo.
echo [2/3] Frontend (ui-islands) -^> ui.js / ui.css / login.js:
echo       these are include_str! inputs of the server crate, so a frontend
echo       rebuild also forces the Rust relink in step 3. That is expected.
if defined FAST (
  echo     --fast given: skipping the frontend scan and npm build entirely.
  goto front_done
)
call :check_frontend_stale
if defined UI_STALE (goto rebuild_ui)
echo     ui.js is up to date with ui-islands sources -^> skipped (use --force to rebuild anyway).
goto front_done

:rebuild_ui
echo     Frontend sources are newer than ui.js -^> rebuilding (npm run build in ui-islands)...
pushd "%ISLANDS_DIR%"
if errorlevel 1 (
  echo [ERROR] Cannot enter %ISLANDS_DIR%
  popd
  goto fail
)
call npm run build
set "NPM_RC=%ERRORLEVEL%"
popd
if not "%NPM_RC%"=="0" (
  echo [ERROR] ui-islands build failed with exit code %NPM_RC%.
  goto fail
)
echo [2/3 evidence] After vite (compare with [0/3]^):
if exist "%UIJS%" (
  set "UIJS_AFTER="
  for /f "delims=" %%F in ("%UIJS%") do set "UIJS_AFTER=%%~tF"
  for /f "delims=" %%F in ("%UIJS%") do echo     ui.js   %%~tF  ^(%%~zF bytes^)  %%F
  if "!UIJS_AFTER!"=="!UIJS_BEFORE!" (
    echo     ui.js timestamp unchanged -^> vite wrote identical bytes.
  ) else (
    echo     ui.js timestamp moved -^> bundle replaced; step 3 will relink the exe.
  )
) else (
  echo [ERROR] ui.js missing after vite build: %UIJS%
  goto fail
)

:front_done
echo.
echo [3/3] Building release server ^(cargo decides: Fresh = no work^)...
REM cargo's warnings are captured, not printed: they are pre-existing triage
REM debt and add nothing to a build log. They are dumped only on failure.
REM Never "fix" the noise with RUSTFLAGS (e.g. --cap-lints=allow): RUSTFLAGS
REM is part of cargo's fingerprint, so touching it invalidates the whole
REM dependency graph and forces a full rebuild -- the opposite of a quiet
REM incremental build.
cargo build --manifest-path "%MANIFEST%" %PKG% %BIN% --release %LOCKARG% > "%CARGO_LOG%" 2>&1
if errorlevel 1 (
  echo [ERROR] cargo release build failed. Output:
  type "%CARGO_LOG%"
  goto fail
)
for /f "tokens=*" %%L in ('findstr /c:"Finished " "%CARGO_LOG%"') do echo     %%L
set "CARGO_FRESH="
findstr /c:"Fresh agent2api-server" "%CARGO_LOG%" >nul && set "CARGO_FRESH=1"
if defined CARGO_FRESH (
  echo     Fresh: neither Rust sources nor the embedded ui.js/ui.css changed,
  echo     so cargo did NOT recompile or relink. The exe is current.
) else (
  echo     Compiled/relinked: something in the fingerprint moved -- a .rs file,
  echo     or the embedded frontend bundle built in step 2.
)
echo.
echo [3/3 evidence] After cargo (compare with [0/3]^):
if exist "%EXE%" (
  set "EXE_AFTER="
  for /f "delims=" %%F in ("%EXE%") do set "EXE_AFTER=%%~tF"
  for /f "delims=" %%F in ("%EXE%") do echo     exe     %%~tF  ^(%%~zF bytes^)  %%F
  if "!EXE_AFTER!"=="!EXE_BEFORE!" (
    echo     exe timestamp unchanged -^> nothing needed rebuilding.
  ) else (
    echo     exe timestamp moved -^> release exe replaced.
  )
) else (
  echo [ERROR] Artifact missing: %EXE%
  goto fail
)

echo.
echo Done. Start it with:
echo   powershell -ExecutionPolicy Bypass -File .\start-plugin-server.ps1
set "RC=0"
goto done

REM Compare newest ui-islands source against the produced ui.js.
REM dir /s /b /od lists oldest first, so the LAST line reported is the
REM winner = newest file. --force skips this whole check (always stale).
:check_frontend_stale
set "UI_STALE="
if defined FORCE_UI set "UI_STALE=1" & goto :eof
if not exist "%UIJS%" set "UI_STALE=1" & goto :eof
if not exist "%ISLANDS_DIR%\package.json" goto :eof
set "PROBE="
for /f "delims=" %%F in ('dir /s /b /od "%ISLANDS_DIR%\src\*.ts" "%ISLANDS_DIR%\src\*.tsx" 2^>nul') do set "PROBE=%%F"
if not defined PROBE goto :eof
if not exist "!PROBE!" goto :eof
for /f "delims=" %%F in ("!PROBE!") do set "PROBE_TIME=%%~tF"
for /f "delims=" %%F in ("%UIJS%") do set "UIJS_TIME=%%~tF"
echo     newest source: !PROBE_TIME!  !PROBE!
echo     current ui.js: !UIJS_TIME!  %UIJS%
if "!PROBE_TIME!"=="!UIJS_TIME!" goto :eof
REM Timestamp text compare: the probe differs from the ui.js snapshot.
REM Which one moved is not decidable from a minute-resolution timestamp
REM alone; the safe direction is rebuild (false rebuild >>> stale page).
REM Use --force if you want to force it even when the timestamps match.
set "UI_STALE=1"
goto :eof

:fail
set "RC=%ERRORLEVEL%"
if "%RC%"=="0" set "RC=1"
echo.
echo [ERROR] %MODE% failed with exit code %RC%.
if defined LOCKARG (
    echo.
    echo If the output above says the lock file needs to be updated, a Cargo.toml
    echo dependency changed without refreshing Cargo.lock. Bump it once with:
    echo   %ME% --nolock
    echo then commit Cargo.lock. Using --nolock permanently is not a fix.
)
goto done

:done
if "%DO_PAUSE%"=="1" pause
endlocal & exit /b %RC%
