//! Port of `src/services/system.ts`: CPU, RAM and battery for the widgets.

use std::cell::OnceCell;

use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::native::win32::{Power, cpu_usage, memory_status, power_status};
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

const HISTORY: usize = 24;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemState {
    pub cpu: u32,
    pub ram: u32,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub cpu_history: Vec<f64>,
    pub battery: Power,
}

thread_local! {
    pub static SYSTEM: Store<SystemState> = Store::default();
    static POLLER: OnceCell<Poller> = const { OnceCell::new() };
}

pub fn system() -> SystemState {
    SYSTEM.with(|s| s.get().clone())
}

/// CPU and RAM every 1.5 s while some widget shows them.
pub fn system_poller() -> Poller {
    POLLER.with(|p| {
        p.get_or_init(|| {
            cpu_usage(); // prime the first delta
            Poller::new(1500, false, |_| {
                let cpu = js_round(cpu_usage()) as u32;
                let mem = memory_status();
                SYSTEM.with(|s| {
                    s.update(|st| {
                        st.cpu = cpu;
                        st.ram = mem.load;
                        st.ram_used_gb = mem.used as f64 / 1024f64.powi(3);
                        st.ram_total_gb = mem.total as f64 / 1024f64.powi(3);
                        st.cpu_history.push(cpu as f64);
                        let excess = st.cpu_history.len().saturating_sub(HISTORY);
                        st.cpu_history.drain(..excess);
                    })
                });
            })
        })
        .clone()
    })
}

fn read_battery() {
    let power = power_status();
    SYSTEM.with(|s| s.update_if_changed(|st| st.battery = power));
}

/// The battery, read when Windows reports a change (WM_POWERBROADCAST for each percent of charge
/// and each plug/unplug) instead of with the CPU/RAM sampling. Returns the release function.
pub fn battery_watch() -> Unsub {
    read_battery();
    on_shell_event(|e| {
        if *e == ShellEvent::Power {
            read_battery();
        }
    })
}
