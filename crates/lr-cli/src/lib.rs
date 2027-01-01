//! The `localrunner` binary's library: the composition root (`build`), the role startup
//! (`roles`) and the commands (`commands`).

#[macro_use]
mod output;

pub mod actions_runner;
pub mod admin;
pub mod broker_admin;
pub mod broker_local;
pub mod build;
pub mod commands;
pub mod config_drift;
pub mod config_edit;
pub mod control;
pub mod dashboard;
pub mod dashboard_channel;
pub mod dashboard_history;
pub mod dashboard_model;
mod dashboard_reads;
pub mod doctor;
pub mod facts;
pub mod fs_files;
pub mod git_repo;
pub mod host;
pub mod host_load;
pub mod hub_watch;
pub mod init;
pub mod ipc_client;
pub mod join;
pub mod layer_store;
pub mod link_report;
pub mod load_model;
pub mod needs_rows;
pub mod net;
pub mod os_service;
pub mod paths;
pub mod profile_card;
pub mod profiles_page;
pub mod profiles_view;
pub mod project_forget;
pub mod purge;
pub mod release;
pub mod render;
pub mod roles;
pub mod run_mark;
pub mod runner_channel;
pub mod runner_config;
pub mod runner_file;
pub mod runner_keys;
pub mod runner_lock;
pub mod runner_reload;
pub mod runner_rows;
pub mod secrets;
pub mod state_dir;
pub mod stop_events;
pub mod unit_env;
pub mod unmanaged_hooks;
pub mod upgrade_lock;
