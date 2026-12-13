//! Put the virtual monitor on the chosen side of the others, through Mutter's
//! DisplayConfig. The change is temporary: it lasts as long as the monitor.

use std::collections::HashMap;

use anyhow::{Context, Result};
use zbus::{blocking::Connection, zvariant::Value};

use crate::mapping::{self, LogicalMonitor, MonitorId, State};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Where a `w`x`h` monitor goes: flush against the outermost monitor on that
/// side, so it touches one and overlaps none. `None` leaves it where it is.
fn place(others: &[Rect], w: i32, h: i32, position: &str) -> Option<(i32, i32)> {
    let others = others.iter().copied();
    Some(match position {
        "left" => {
            let n = others.min_by_key(|r| r.x)?;
            (n.x - w, n.y)
        }
        "right" => {
            let n = others.max_by_key(|r| r.x + r.w)?;
            (n.x + n.w, n.y)
        }
        "above" => {
            let n = others.min_by_key(|r| r.y)?;
            (n.x, n.y - h)
        }
        "below" => {
            let n = others.max_by_key(|r| r.y + r.h)?;
            (n.x, n.y + n.h)
        }
        _ => return None,
    })
}

/// Move the virtual monitor with `serial`. "auto" leaves Mutter's choice.
pub fn apply(serial: &str, position: &str) -> Result<()> {
    if position == "auto" {
        return Ok(());
    }
    let conn = Connection::session()?;
    let display = mapping::display_config(&conn)?;
    let (config_serial, monitors, logical, props): State = display
        .call("GetCurrentState", &())
        .context("reading the monitor layout")?;
    // Mutter's layout-mode 1 sizes logical monitors after scaling.
    let scaled = props.get("layout-mode").and_then(|v| u32::try_from(v).ok()) != Some(2);

    // Connector to current mode id and its size.
    let current: HashMap<&str, (&str, i32, i32)> = monitors
        .iter()
        .filter_map(|((connector, ..), modes, _)| {
            let (id, w, h, ..) = modes.iter().find(|mode| {
                mode.6
                    .get("is-current")
                    .is_some_and(|v| bool::try_from(v) == Ok(true))
            })?;
            Some((connector.as_str(), (id.as_str(), *w, *h)))
        })
        .collect();
    let size = |lm: &LogicalMonitor| {
        let (_, w, h) = current.get(lm.5.first()?.0.as_str())?;
        // Odd transforms are the quarter turns.
        let (w, h) = if lm.3 % 2 == 1 { (*h, *w) } else { (*w, *h) };
        let scale = if scaled { lm.2 } else { 1.0 };
        Some((
            (f64::from(w) / scale).round() as i32,
            (f64::from(h) / scale).round() as i32,
        ))
    };
    let is_ours = |ids: &[MonitorId]| ids.iter().any(|(.., s)| s == serial);

    let mut rects = Vec::new();
    for lm in &logical {
        let (w, h) = size(lm).context("a monitor has no current mode")?;
        rects.push(Rect {
            x: lm.0,
            y: lm.1,
            w,
            h,
        });
    }
    let ours = logical
        .iter()
        .position(|lm| is_ours(&lm.5))
        .context("the virtual monitor is not in the layout")?;
    let others: Vec<Rect> = rects
        .iter()
        .enumerate()
        .filter_map(|(i, r)| (i != ours).then_some(*r))
        .collect();
    let Some((x, y)) = place(&others, rects[ours].w, rects[ours].h, position) else {
        return Ok(());
    };
    rects[ours].x = x;
    rects[ours].y = y;
    // Mutter wants the layout to start at 0,0.
    let left = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let top = rects.iter().map(|r| r.y).min().unwrap_or(0);

    let new: Vec<_> = logical
        .iter()
        .zip(&rects)
        .map(|(lm, r)| {
            let outputs: Vec<(&str, &str, HashMap<&str, Value>)> =
                lm.5.iter()
                    .filter_map(|(connector, ..)| {
                        let (mode, ..) = current.get(connector.as_str())?;
                        Some((connector.as_str(), *mode, HashMap::new()))
                    })
                    .collect();
            (r.x - left, r.y - top, lm.2, lm.3, lm.4, outputs)
        })
        .collect();
    // Method 1: temporary, so GNOME asks no "keep these settings?" question.
    let properties: HashMap<&str, Value> = HashMap::new();
    display
        .call::<_, _, ()>(
            "ApplyMonitorsConfig",
            &(config_serial, 1u32, new, properties),
        )
        .context("GNOME refused the layout; arrange it in Settings > Displays")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_flush_against_the_outermost_monitor() {
        let laptop = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let external = Rect {
            x: 1920,
            y: 200,
            w: 2560,
            h: 1440,
        };
        let both = [laptop, external];
        assert_eq!(place(&both, 2000, 1200, "right"), Some((4480, 200)));
        assert_eq!(place(&both, 2000, 1200, "left"), Some((-2000, 0)));
        assert_eq!(place(&both, 2000, 1200, "above"), Some((0, -1200)));
        assert_eq!(place(&both, 2000, 1200, "below"), Some((1920, 1640)));
        assert_eq!(place(&both, 2000, 1200, "auto"), None);
        assert_eq!(place(&[], 2000, 1200, "left"), None);
    }
}
