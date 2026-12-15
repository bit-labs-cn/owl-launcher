#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod background;
mod commands;
mod config;
mod gateway;
mod models;
mod process;
mod scan;
mod state;

use state::AppState;
use std::sync::atomic::Ordering;
use tauri::Manager;

fn main() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::scan_apps,
            commands::open_workspace,
            commands::switch_workspace,
            commands::close_workspace,
            commands::get_config,
            commands::save_config,
            commands::apps,
            commands::sites,
            commands::set_site_link,
            commands::set_backend_port,
            commands::set_domain_suffix,
            commands::set_domain,
            commands::set_target_overrides,
            commands::target_launches,
            commands::start_app,
            commands::start_workspace,
            commands::stop_workspace,
            commands::stop_app,
            commands::restart_app,
            commands::start_target,
            commands::stop_target,
            commands::restart_target,
            commands::stop_all,
            commands::get_statuses,
            commands::get_logs,
            commands::clear_logs,
            commands::open_url,
            commands::pick_directory,
            commands::gateway_status,
            commands::sync_gateway,
            commands::authorize_gateway_hosts,
            commands::install_gateway,
            commands::apply_gateway,
        ])
        .setup(|app| {
            let paths = config::resolve_paths(app.handle());
            let cfg = config::load(&paths.state_dir);
            let state = AppState::new(cfg, paths.state_dir.clone(), paths.dev_dir.clone());
            app.manage(state.clone());

            // 窗口在这里创建，才能给 WebView2 指定一个确实可写的数据目录。
            tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("owl 启动器")
            .inner_size(1400.0, 900.0)
            .min_inner_size(1100.0, 700.0)
            .center()
            // 工作空间用 HTML5 拖拽，必须关掉 WebView2 内置的拖放处理器。
            .disable_drag_drop_handler()
            .data_directory(paths.webview_dir.clone())
            .build()?;

            // 上次异常退出可能留下指向死端口的路由，启动后清一次并补齐网关配置；不阻塞窗口显示。
            let inner = state.inner.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                gateway::ensure_initialized(&inner);
                gateway::clear_if_stale(&inner);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let state = window.state::<AppState>();
                let stop_on_exit = state.inner.cfg.lock().unwrap().stop_on_exit;
                if !stop_on_exit {
                    return;
                }
                if state.inner.shutting_down.swap(true, Ordering::SeqCst) {
                    return;
                }
                process::kill_all_blocking(&state.inner);
                gateway::shutdown(&state.inner);
            }
        });

    let app = builder
        .build(tauri::generate_context!())
        .expect("启动 owl-launcher 失败");

    app.run(|handle, event| {
        if let tauri::RunEvent::ExitRequested { .. } = event {
            if let Some(state) = handle.try_state::<AppState>() {
                if state.inner.cfg.lock().unwrap().stop_on_exit
                    && !state.inner.shutting_down.swap(true, Ordering::SeqCst)
                {
                    process::kill_all_blocking(&state.inner);
                    gateway::shutdown(&state.inner);
                }
            }
        }
    });
}
