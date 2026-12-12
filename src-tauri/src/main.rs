#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if ai_gent_lib::try_run_cli_from_env() {
        return;
    }
    ai_gent_lib::run();
}
