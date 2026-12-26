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
if not "%errorlevel%"=="0" exit /b 1

echo Checking isolated background shutdown requests...
cargo test --locked -p AutoKey window::tests::background_window_requests_do_not_wait_for_ui_message_pump -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking combination capture without concurrent workflows or settings edits...
cargo test --locked -p AutoKey hook::tests::injected_up_and_independent_raw_up_retire_combo_capture -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking held keys through the keyboard handler and hidden receiver...
cargo test --locked -p AutoKey hook::replay::held_keys_through_handler_and_resident -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking monitor counts across restarts without competing workflows...
cargo test --locked -p AutoKey monitor::tests::monitor_start_stop_and_restart_keep_accumulated_counts -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking text-only monitoring with a hidden receiver...
cargo test --locked -p AutoKey monitor::text::tests::text_only_profile_roundtrip_and_real_hidden_session -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking foreground arrow slots and ordinary keys with an isolated receiver...
cargo test --locked -p AutoKey engine::tests::foreground_arrow_slots_use_system_route_and_ordinary_keys_stay_messages -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking navigation recovery with simulated pixels and keys...
cargo test --locked -p AutoKey navigation::tests::recovery::controller_escapes_unmodeled_middle_ledge_after_vertical_stalls -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1
cargo test --locked -p AutoKey navigation::tests::recovery::controller_reviews_interrupted_lift_without_manual_movement -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1
cargo test --locked -p AutoKey navigation::tests::recovery::blocked_drop_reviews_unregistered_strand -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1
cargo test --locked -p AutoKey navigation::tests::controller_recovers_from_false_rope_and_releases_on_loss -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1
cargo test --locked -p AutoKey navigation::tests::recovery::controller_retries_stalls_and_resumes_rope_without_jumping -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

cargo test --locked -p AutoKey navigation::tests::recovery::recovery_rearms_after_occlusion_and_repeated_stalls_unless_stopped -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Checking rotating arrow confirmation and manual takeover...
cargo test --locked -p AutoKey navigation::tests::series::rotating_collection_preview_retry_and_manual_takeover -- --ignored --exact
if not "%errorlevel%"=="0" exit /b 1

echo Building release executable...
cargo build --locked --release
if not "%errorlevel%"=="0" exit /b 1

echo Running startup and hotkey smoke checks...
if /i "%~1"=="-BackgroundOnly" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKey.exe" -BackgroundOnly
) else if /i "%~1"=="-LifecycleOnly" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKey.exe" -LifecycleOnly
) else (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\packaged-startup-smoke.ps1" -ExePath "%CD%\target\release\AutoKey.exe"
)
if not "%errorlevel%"=="0" exit /b 1

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%CD%\scripts\publish.ps1"
exit /b %errorlevel%
