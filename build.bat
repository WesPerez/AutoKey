@echo off
setlocal
cd /d "%~dp0"

where cargo >nul 2>&1
if errorlevel 1 (
    echo Rust/Cargo was not found. Install Rust from https://rustup.rs/
    exit /b 1
)

echo Running tests...
cargo test --locked --workspace --all-targets
if errorlevel 1 exit /b 1

echo Checking isolated background shutdown requests...
cargo test --locked -p AutoKeyRust window::tests::background_window_requests_do_not_wait_for_ui_message_pump -- --ignored --exact
if errorlevel 1 exit /b 1

echo Checking held keys through the keyboard handler and hidden receiver...
cargo test --locked -p AutoKeyRust hook::replay::held_keys_through_handler_and_resident -- --ignored --exact
if errorlevel 1 exit /b 1

echo Checking monitor counts across restarts without competing workflows...
cargo test --locked -p AutoKeyRust monitor::tests::monitor_start_stop_and_restart_keep_accumulated_counts -- --ignored --exact
if errorlevel 1 exit /b 1

echo Checking foreground arrow slots and ordinary keys with an isolated receiver...
cargo test --locked -p AutoKeyRust engine::tests::foreground_arrow_slots_use_system_route_and_ordinary_keys_stay_messages -- --ignored --exact
if errorlevel 1 exit /b 1

echo Checking navigation recovery with simulated pixels and keys...
cargo test --locked -p AutoKeyRust navigation::tests::controller_recovers_from_false_rope_and_releases_on_loss -- --ignored --exact
if errorlevel 1 exit /b 1

echo Building release executable...
cargo build --locked --release
if errorlevel 1 exit /b 1

echo Running startup and hotkey smoke checks...
if /i "%~1"=="-BackgroundOnly" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKeyRust.exe" -BackgroundOnly
) else if /i "%~1"=="-LifecycleOnly" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKeyRust.exe" -LifecycleOnly
) else (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKeyRust.exe"
)
if errorlevel 1 exit /b 1

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\publish.ps1"
exit /b %errorlevel%
