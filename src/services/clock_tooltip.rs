//! Port of `src/services/clock-tooltip.ts`: what the Windows clock's hover tip says: the long date
//! and the time in the user's regional formats, then each of Windows' additional clocks
//! ("Tóquio: 02:35 · amanhã").

use crate::native::clocks::additional_clocks;
use crate::native::locale_format::{format_date, format_time, utc_time};
use crate::services::clock::local::local_time;
use crate::services::clock::now_ms;

pub fn clock_tip() -> Vec<String> {
    let now = now_ms();
    let mut lines = vec![format_date(now, true), format_time(now, false, false)];
    let here = local_time(now);
    let today = (here.wYear, here.wMonth, here.wDay);
    for clock in additional_clocks(now) {
        // The zone's wall clock, read as UTC so the local zone does not shift it again.
        let there = now + clock.offset as f64 * 60_000.0;
        let t = utc_time(there);
        let day = (t.wYear, t.wMonth, t.wDay);
        let when = if day > today {
            " · jutro"
        } else if day < today {
            " · wczoraj"
        } else {
            ""
        };
        lines.push(format!("{}: {}{when}", clock.name, format_time(there, false, true)));
    }
    lines
}
