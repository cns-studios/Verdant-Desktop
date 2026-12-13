mod auth;
mod callback_page;
mod commands;
mod crypto;
mod db;
mod gmail;
mod imap_client;
mod logger;
mod mime;
mod smtp_send;
mod state;
mod smart_inbox;
mod sync;

use std::collections::HashMap;
use std::sync::Arc;

use db::init_db;
use rusqlite::Connection;
use state::DbState;
use tauri::Manager;
use tauri::{tray::{TrayIconBuilder, TrayIconEvent}, menu::{MenuBuilder, MenuItemBuilder}};
use tokio::sync::Mutex;

use commands::app_config::{AppConfigState, get_app_config, load_app_config, update_app_config};

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let quit_i = MenuItemBuilder::with_id("quit", "Quit").build(app)?;
    let show_i = MenuItemBuilder::with_id("show", "Show Verdant").build(app)?;
    let menu = MenuBuilder::new(app).item(&show_i).item(&quit_i).build()?;

    let mut builder = TrayIconBuilder::with_id(commands::app_icon::TRAY_ID)
        .menu(&menu)
        .on_menu_event(|app: &tauri::AppHandle, event| match event.id.as_ref() {
            "quit" => app.exit(0),
            "show" => show_main_window(app),
            _ => {}
        })
        .on_tray_icon_event(|tray: &tauri::tray::TrayIcon, event| {
            if let TrayIconEvent::Click { .. } = event {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--update") {
        tauri::async_runtime::block_on(commands::updater::handle_cli_update());
        return;
    }

    let _ = dotenvy::from_filename("../.env").or_else(|_| dotenvy::from_filename(".env"));

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .expect("Failed to resolve app data dir");
            std::fs::create_dir_all(&data_dir).expect("Failed to create app data dir");
            let db_path = data_dir.join("emails.db");

            let conn = Connection::open(&db_path).expect("Failed to open DB");
            let _ = conn.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-16000;",
            );
            init_db(&conn).expect("Failed to init DB");

            let initial_active_id = db::get_active_account(&conn)
                .ok()
                .flatten()
                .map(|a| a.id)
                .unwrap_or(0);

            let state = Arc::new(DbState {
                conn: Mutex::new(conn),
                tokens: Mutex::new(HashMap::new()),
                active_account_id: Mutex::new(initial_active_id),
                sync_handles: Mutex::new(HashMap::new()),
                rate_limited_until: Mutex::new(HashMap::new()),
            });

            app.manage(state.clone());
            let app_config = load_app_config(&app.handle().clone());
            callback_page::set_appearance(callback_page::Appearance {
                theme: app_config.theme.clone(),
                color: app_config.color.clone(),
                lang: app_config.language.clone(),
                icon: app_config.app_icon.clone(),
            });
            app.manage(AppConfigState(Mutex::new(app_config)));

            logger::init(app.path().app_log_dir().ok().as_deref());

            let state_for_sync = state.clone();
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                sync::start_all_sync_tasks(app_handle, state_for_sync).await;
            });

            // The tray is optional: some Linux desktops have no AppIndicator host (or the
            // library is missing). That must never stop the app from starting.
            if let Err(e) = build_tray(app) {
                log::error!("Tray icon unavailable, continuing without it: {e}");
            }

            commands::app_icon::apply_saved(&app.handle().clone());

            #[cfg(debug_assertions)]
            {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.navigate(url::Url::parse("http://localhost:5173").expect("invalid dev url"));
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppConfigState>();
                let run_in_background = tauri::async_runtime::block_on(async {
                    let s = state.0.lock().await;
                    s.run_in_background
                });

                // Only hide to the tray when there is a tray to restore from.
                let has_tray = window.app_handle().tray_by_id(commands::app_icon::TRAY_ID).is_some();
                if run_in_background && has_tray && window.label() == "main" {
                    let _ = window.hide();
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            update_app_config,
            get_app_config,
            commands::app_icon::set_app_icon,

            commands::discord::discord_set_activity,
            commands::discord::discord_clear_activity,

            commands::autostart::autostart_enable,
            commands::autostart::autostart_disable,
            commands::autostart::autostart_is_enabled,

            commands::auth::connect_gmail,
            commands::auth::auth_status,
            commands::auth::logout,
            commands::auth::get_user_profile,

            commands::accounts::list_accounts,
            commands::accounts::switch_account,
            commands::accounts::remove_account,
            commands::accounts::add_gmail_account,
            commands::accounts::add_imap_account,
            commands::accounts::add_gmx_account,
            commands::accounts::test_imap_credentials,
            commands::accounts::get_active_account_info,

            commands::mail::sync_emails,
            commands::mail::sync_mailbox,
            commands::mail::sync_mailbox_page,
            commands::mail::get_emails,
            commands::mail::get_email,
            commands::mail::set_email_read_status,
            commands::mail::toggle_starred,
            commands::mail::archive_email,
            commands::mail::trash_email,
            commands::mail::permanent_delete_email,
            commands::mail::restore_from_trash,
            commands::mail::move_to_inbox,
            commands::mail::sync_imap_mailbox_page,
            commands::mail::deep_search_emails,
            commands::mail::get_mailbox_counts,
            commands::mail::clear_local_data,
            commands::mail::get_inbox_threads,
            commands::mail::get_thread_messages,
            commands::mail::mark_thread_read,
            commands::mail::mark_emails_read,
            smart_inbox::get_inbox_categories,
            smart_inbox::get_smart_inbox_enabled,
            smart_inbox::categorize_inbox,
            smart_inbox::preview_inbox_categories,
            smart_inbox::abort_categorize_inbox,
            smart_inbox::get_categorize_progress,
            smart_inbox::rename_inbox_category,
            smart_inbox::get_category_emails,
            smart_inbox::get_category_threads,
            smart_inbox::move_emails_to_category,
            smart_inbox::set_smart_inbox_enabled,

            commands::compose::send_email,
            commands::compose::save_draft,
            commands::compose::send_existing_draft,

            commands::attachments::download_attachment,

            commands::updater::check_for_updates,
            commands::updater::download_latest_update,
            commands::updater::install_and_relaunch,
            commands::updater::get_changelog,
            commands::shell::open_external_url,
            commands::shell::fetch_remote_image,
            commands::unsubscribe::unsubscribe_from_list,
            commands::sender_cleanup::clean_up_sender,
            commands::subscriptions::get_subscriptions,
            commands::subscriptions::get_sender_emails,
            commands::subscriptions::unsubscribe_sender,
            commands::subscriptions::get_blocked_senders,
            commands::subscriptions::unblock_sender,

            commands::window::get_startup_flags,
            commands::window::hide_main_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
