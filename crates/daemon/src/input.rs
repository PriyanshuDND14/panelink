//! A virtual touchscreen and pen on `/dev/uinput`, fed by the device's input.
//!
//! They are two devices because Linux treats them differently: libinput makes
//! one a touchscreen and the other a drawing tablet, and GNOME maps each to a
//! monitor by its vendor and product id.

use anyhow::{Context, Result};
use evdev::{
    AbsInfo, AbsoluteAxisCode as Abs, AttributeSet, BusType, EventType, InputEvent, InputId,
    KeyCode, PropType, SynchronizationCode, UinputAbsSetup, uinput::VirtualDevice,
};
use panelink_protocol::{Action, MAX_POINTERS, Pointer, Tool};

/// Vendor id of both virtual devices ("PL").
pub const VENDOR: u16 = 0x504C;
/// Product id of the virtual touchscreen.
pub const TOUCH_PRODUCT: u16 = 1;
/// Product id of the virtual pen.
pub const PEN_PRODUCT: u16 = 2;

/// Largest coordinate and pressure, the protocol's full range.
const MAX: i32 = u16::MAX as i32;
const MAX_TILT: i32 = 90;
/// libinput reads tilt in degrees when there are this many units per radian.
const TILT_UNITS_PER_RADIAN: i32 = 57;

/// The two virtual devices.
pub struct Input {
    touch: VirtualDevice,
    pen: VirtualDevice,
    state: State,
    // Reused for every input message.
    touch_events: Vec<InputEvent>,
    pen_events: Vec<InputEvent>,
}

impl Input {
    /// Create the devices for a screen of this many pixels at this density.
    pub fn create(width: u32, height: u32, dpi: u16) -> Result<Self> {
        // libinput rejects a tablet without a physical size. The density
        // comes from the device, so keep it plausible.
        let dpi = f64::from(dpi.clamp(80, 800));
        let per_mm = |px: u32| (f64::from(MAX) / (f64::from(px) * 25.4 / dpi)).round() as i32;
        let (x, y) = (per_mm(width), per_mm(height));
        let axis = |code, min, max, resolution| {
            UinputAbsSetup::new(code, AbsInfo::new(0, min, max, 0, 0, resolution))
        };

        let touch = device(
            "Panelink Touchscreen",
            TOUCH_PRODUCT,
            &[],
            &[
                axis(Abs::ABS_MT_SLOT, 0, MAX_POINTERS as i32 - 1, 0),
                axis(Abs::ABS_MT_TRACKING_ID, 0, MAX, 0),
                axis(Abs::ABS_MT_POSITION_X, 0, MAX, x),
                axis(Abs::ABS_MT_POSITION_Y, 0, MAX, y),
                axis(Abs::ABS_MT_PRESSURE, 0, MAX, 0),
            ],
        )?;
        let pen = device(
            "Panelink Pen",
            PEN_PRODUCT,
            &[
                KeyCode::BTN_TOOL_PEN,
                KeyCode::BTN_TOOL_RUBBER,
                KeyCode::BTN_TOUCH,
                KeyCode::BTN_STYLUS,
            ],
            &[
                axis(Abs::ABS_X, 0, MAX, x),
                axis(Abs::ABS_Y, 0, MAX, y),
                axis(Abs::ABS_PRESSURE, 0, MAX, 0),
                axis(Abs::ABS_TILT_X, -MAX_TILT, MAX_TILT, TILT_UNITS_PER_RADIAN),
                axis(Abs::ABS_TILT_Y, -MAX_TILT, MAX_TILT, TILT_UNITS_PER_RADIAN),
            ],
        )?;
        Ok(Self {
            touch,
            pen,
            state: State::default(),
            touch_events: Vec::new(),
            pen_events: Vec::new(),
        })
    }

    /// Inject the pointers of one input message.
    pub fn inject(&mut self, pointers: &[Pointer]) -> Result<()> {
        self.touch_events.clear();
        self.pen_events.clear();
        self.state
            .translate(pointers, &mut self.touch_events, &mut self.pen_events);
        if !self.touch_events.is_empty() {
            self.touch.emit(&self.touch_events)?;
        }
        if !self.pen_events.is_empty() {
            self.pen.emit(&self.pen_events)?;
        }
        Ok(())
    }
}

fn device(
    name: &str,
    product: u16,
    keys: &[KeyCode],
    axes: &[UinputAbsSetup],
) -> Result<VirtualDevice> {
    let direct: AttributeSet<PropType> = [PropType::DIRECT].into_iter().collect();
    let mut builder = VirtualDevice::builder()
        .context("cannot open /dev/uinput; see docs/DEVELOPMENT.md 1.5")?
        .name(name)
        .input_id(InputId::new(BusType::BUS_VIRTUAL, VENDOR, product, 1))
        .with_properties(&direct)?;
    if !keys.is_empty() {
        builder = builder.with_keys(&keys.iter().copied().collect::<AttributeSet<_>>())?;
    }
    for axis in axes {
        builder = builder.with_absolute_axis(axis)?;
    }
    builder
        .build()
        .with_context(|| format!("creating the {name} device"))
}

/// What is currently down, so hostile or inconsistent input cannot leave the
/// devices in an impossible state.
#[derive(Default)]
struct State {
    /// Pointer id of the finger in each multitouch slot.
    slots: [Option<u8>; MAX_POINTERS],
    next_tracking_id: u16,
    /// The pen tool in range, and whether its tip is down.
    pen: Option<(Tool, bool)>,
}

impl State {
    fn translate(
        &mut self,
        pointers: &[Pointer],
        touch: &mut Vec<InputEvent>,
        pen: &mut Vec<InputEvent>,
    ) {
        for p in pointers.iter().take(MAX_POINTERS) {
            match p.tool {
                Tool::Finger => self.finger(p, touch),
                Tool::Stylus | Tool::Eraser => self.stylus(p, pen),
            }
        }
    }

    fn finger(&mut self, p: &Pointer, out: &mut Vec<InputEvent>) {
        let held = self.slots.iter().position(|s| *s == Some(p.id));
        let (slot, new) = match (p.action, held) {
            (Action::Down | Action::Move, Some(slot)) => (slot, false),
            (Action::Down, None) => match self.slots.iter().position(Option::is_none) {
                Some(slot) => (slot, true),
                None => return,
            },
            (Action::Up | Action::Cancel, Some(slot)) => {
                self.slots[slot] = None;
                out.push(abs(Abs::ABS_MT_SLOT, slot as i32));
                out.push(abs(Abs::ABS_MT_TRACKING_ID, -1));
                return;
            }
            // Fingers do not hover, and only Down starts a contact.
            _ => return,
        };
        out.push(abs(Abs::ABS_MT_SLOT, slot as i32));
        if new {
            self.slots[slot] = Some(p.id);
            out.push(abs(
                Abs::ABS_MT_TRACKING_ID,
                i32::from(self.next_tracking_id),
            ));
            self.next_tracking_id = self.next_tracking_id.wrapping_add(1);
        }
        out.push(abs(Abs::ABS_MT_POSITION_X, p.x.into()));
        out.push(abs(Abs::ABS_MT_POSITION_Y, p.y.into()));
        out.push(abs(Abs::ABS_MT_PRESSURE, p.pressure.into()));
    }

    fn stylus(&mut self, p: &Pointer, out: &mut Vec<InputEvent>) {
        let tool_key = |tool| match tool {
            Tool::Eraser => KeyCode::BTN_TOOL_RUBBER,
            _ => KeyCode::BTN_TOOL_PEN,
        };
        let was_down = match self.pen {
            Some((tool, down)) if tool == p.tool => down,
            Some((other, _)) => {
                // One tool must leave, in its own frame, before the next enters.
                leave(tool_key(other), out);
                out.push(InputEvent::new(
                    EventType::SYNCHRONIZATION.0,
                    SynchronizationCode::SYN_REPORT.0,
                    0,
                ));
                self.pen = None;
                false
            }
            None => false,
        };
        let down = match p.action {
            Action::Down => true,
            Action::Move if was_down => true,
            Action::Up | Action::Hover => false,
            Action::Move => return,
            Action::Cancel => {
                if self.pen.take().is_some() {
                    leave(tool_key(p.tool), out);
                }
                return;
            }
        };
        self.pen = Some((p.tool, down));
        let tilt = |t: i8| i32::from(t).clamp(-MAX_TILT, MAX_TILT);
        out.extend([
            abs(Abs::ABS_X, p.x.into()),
            abs(Abs::ABS_Y, p.y.into()),
            abs(Abs::ABS_PRESSURE, if down { p.pressure.into() } else { 0 }),
            abs(Abs::ABS_TILT_X, tilt(p.tilt_x)),
            abs(Abs::ABS_TILT_Y, tilt(p.tilt_y)),
            key(tool_key(p.tool), true),
            key(KeyCode::BTN_STYLUS, p.button),
            key(KeyCode::BTN_TOUCH, down),
        ]);
    }
}

/// Release the tip and button, and take the tool out of range.
fn leave(tool: KeyCode, out: &mut Vec<InputEvent>) {
    out.extend([
        abs(Abs::ABS_PRESSURE, 0),
        key(KeyCode::BTN_TOUCH, false),
        key(KeyCode::BTN_STYLUS, false),
        key(tool, false),
    ]);
}

fn abs(code: Abs, value: i32) -> InputEvent {
    InputEvent::new(EventType::ABSOLUTE.0, code.0, value)
}

fn key(code: KeyCode, down: bool) -> InputEvent {
    InputEvent::new(EventType::KEY.0, code.0, down.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pointer(id: u8, tool: Tool, action: Action) -> Pointer {
        Pointer {
            id,
            tool,
            action,
            x: 100,
            y: 200,
            pressure: 300,
            tilt_x: 10,
            tilt_y: -20,
            button: false,
        }
    }

    /// Run one message and return (touch, pen) as (type, code, value).
    type Events = Vec<(u16, u16, i32)>;
    fn run(state: &mut State, pointers: &[Pointer]) -> (Events, Events) {
        let (mut touch, mut pen) = (Vec::new(), Vec::new());
        state.translate(pointers, &mut touch, &mut pen);
        let plain = |v: Vec<InputEvent>| {
            v.iter()
                .map(|e| (e.event_type().0, e.code(), e.value()))
                .collect()
        };
        (plain(touch), plain(pen))
    }

    fn values(events: &Events, kind: EventType, code: u16) -> Vec<i32> {
        events
            .iter()
            .filter(|e| e.0 == kind.0 && e.1 == code)
            .map(|e| e.2)
            .collect()
    }

    #[test]
    fn two_fingers_get_their_own_slots_and_ids() {
        let mut s = State::default();
        let down = |id| pointer(id, Tool::Finger, Action::Down);
        let (touch, pen) = run(&mut s, &[down(5), down(9)]);
        let abs = EventType::ABSOLUTE;
        assert_eq!(values(&touch, abs, Abs::ABS_MT_SLOT.0), [0, 1]);
        assert_eq!(values(&touch, abs, Abs::ABS_MT_TRACKING_ID.0), [0, 1]);
        assert!(pen.is_empty());

        let (touch, _) = run(&mut s, &[pointer(5, Tool::Finger, Action::Up)]);
        assert_eq!(values(&touch, abs, Abs::ABS_MT_SLOT.0), [0]);
        assert_eq!(values(&touch, abs, Abs::ABS_MT_TRACKING_ID.0), [-1]);
        // The freed slot is reused with a new tracking id.
        let (touch, _) = run(&mut s, &[down(1)]);
        assert_eq!(values(&touch, abs, Abs::ABS_MT_SLOT.0), [0]);
        assert_eq!(values(&touch, abs, Abs::ABS_MT_TRACKING_ID.0), [2]);
    }

    #[test]
    fn inconsistent_finger_input_is_ignored() {
        let mut s = State::default();
        for action in [Action::Move, Action::Up, Action::Cancel, Action::Hover] {
            assert!(
                run(&mut s, &[pointer(0, Tool::Finger, action)])
                    .0
                    .is_empty()
            );
        }
        let many: Vec<_> = (0..40)
            .map(|id| pointer(id, Tool::Finger, Action::Down))
            .collect();
        let (touch, _) = run(&mut s, &many);
        let slots = values(&touch, EventType::ABSOLUTE, Abs::ABS_MT_SLOT.0);
        assert_eq!(slots.len(), MAX_POINTERS);
        assert!(
            run(&mut s, &[pointer(30, Tool::Finger, Action::Down)])
                .0
                .is_empty()
        );
    }

    #[test]
    fn pen_hovers_draws_and_leaves() {
        let mut s = State::default();
        let pen = |s: &mut State, action| run(s, &[pointer(0, Tool::Stylus, action)]).1;
        let touching = |e: &Events| values(e, EventType::KEY, KeyCode::BTN_TOUCH.0);
        let pressure = |e: &Events| values(e, EventType::ABSOLUTE, Abs::ABS_PRESSURE.0);
        let in_range = |e: &Events| values(e, EventType::KEY, KeyCode::BTN_TOOL_PEN.0);

        // A Move with no Down would press the tip out of nowhere.
        assert!(pen(&mut s, Action::Move).is_empty());

        let hover = pen(&mut s, Action::Hover);
        assert_eq!(
            (in_range(&hover), touching(&hover), pressure(&hover)),
            (vec![1], vec![0], vec![0])
        );
        let down = pen(&mut s, Action::Down);
        assert_eq!((touching(&down), pressure(&down)), (vec![1], vec![300]));
        assert_eq!(touching(&pen(&mut s, Action::Move)), [1]);
        let up = pen(&mut s, Action::Up);
        assert_eq!((in_range(&up), touching(&up)), (vec![1], vec![0]));
        assert_eq!(in_range(&pen(&mut s, Action::Cancel)), [0]);
        assert!(pen(&mut s, Action::Cancel).is_empty());
    }

    #[test]
    fn switching_tools_releases_the_old_one_first() {
        let mut s = State::default();
        run(&mut s, &[pointer(0, Tool::Stylus, Action::Down)]);
        let (_, events) = run(&mut s, &[pointer(0, Tool::Eraser, Action::Down)]);
        let at = |kind: EventType, code, value| {
            events
                .iter()
                .position(|e| *e == (kind.0, code, value))
                .unwrap()
        };
        let released = at(EventType::KEY, KeyCode::BTN_TOOL_PEN.0, 0);
        let synced = at(
            EventType::SYNCHRONIZATION,
            SynchronizationCode::SYN_REPORT.0,
            0,
        );
        let entered = at(EventType::KEY, KeyCode::BTN_TOOL_RUBBER.0, 1);
        assert!(released < synced && synced < entered);
    }
}
