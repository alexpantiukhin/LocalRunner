mod admin;
mod broker_restart;
mod cancel;
mod ci;
#[path = "../common/mod.rs"]
mod common;
mod dashboard;
mod dashboard_events;
mod failures;
mod helper;
mod kit;
mod lifecycle;
mod moved_broker;
mod no_hub;
mod platform_refusal;
mod profiles_page;
mod queue;
mod secret_list;
mod secret_refusal;
mod selection;
mod senders;
mod services;
mod single_machine;
mod slots;
mod support;
mod two_machines;

#[test]
fn helper_process() {
    helper::run_if_requested();
}
