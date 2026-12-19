mod app;
mod cache;
mod dialogs;
mod document_actions;
mod document_store;
mod document_tabs;
mod empty_state;
mod engine;
mod keyboard;
mod layout;
mod navigation;
mod page_geometry;
mod page_paint;
mod page_texture;
mod page_view;
mod poppler_service;
mod print_args;
mod print_choice;
mod print_dialog;
mod print_file;
mod print_flow;
mod print_plan;
mod printing;
mod rendering;
mod service_jobs;
mod service_queue;
mod service_work;
mod session;
mod sidebar;
mod ui_commands;
mod ui_dispatch;
mod ui_helpers;
mod viewer_state;
mod window;

fn main() {
    app::run();
}
