use sdl3::{
    gamepad::Gamepad,
    sys::{power::*, time::*},
};
use std::{mem::MaybeUninit, ptr, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Menu,
    Confirm,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Select(bool),
    Activate,
    Click(bool),
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Stay,
    Hide,
    CloseGame,
}

pub struct Menu {
    pub page: Page,
    pub secondary: bool,
    pub controller: u32,
    pub status: Option<&'static str>,
    pub closing_since: Option<Instant>,
}

impl Menu {
    pub fn new(controller: u32) -> Self {
        Self {
            page: Page::Menu,
            secondary: false,
            controller,
            status: None,
            closing_since: None,
        }
    }

    pub fn handle(&mut self, input: Input) -> Effect {
        use {Effect as E, Input as I, Page as P};
        if input == I::Back {
            return match self.page {
                P::Confirm => {
                    self.page = P::Menu;
                    self.secondary = false;
                    E::Stay
                }
                P::Menu | P::Closing => E::Hide,
            };
        }
        if self.page == P::Closing {
            return E::Stay;
        }
        match input {
            I::Select(right) => {
                self.secondary = right;
                return E::Stay;
            }
            I::Click(right) => self.secondary = right,
            _ => (),
        }
        match (self.page, self.secondary) {
            (P::Menu, false) => E::Hide,
            (P::Menu, true) => {
                self.page = P::Confirm;
                self.secondary = false;
                self.status = None;
                E::Stay
            }
            (P::Confirm, false) => {
                self.page = P::Menu;
                self.secondary = false;
                E::Stay
            }
            (P::Confirm, true) => {
                self.page = P::Closing;
                self.closing_since = Some(Instant::now());
                E::CloseGame
            }
            (P::Closing, _) => E::Stay,
        }
    }

    pub fn close_failed(&mut self, message: &'static str) {
        self.page = Page::Menu;
        self.secondary = false;
        self.closing_since = None;
        self.status = Some(message);
    }
}

#[derive(Default, PartialEq, Eq)]
pub struct Telemetry {
    pub clock: String,
    pub system: Option<String>,
    pub controller: Option<String>,
}

impl Telemetry {
    pub fn read(controller: Option<&Gamepad>) -> Self {
        use sdl3::joystick::PowerLevel;
        let mut system_pct = -1;
        // SDL fills system_pct if the platform can report a battery.
        let state = unsafe { SDL_GetPowerInfo(ptr::null_mut(), &mut system_pct) };
        let system = battery(
            system_pct,
            state == SDL_POWERSTATE_CHARGING,
            state == SDL_POWERSTATE_CHARGED,
        );
        let controller = controller.and_then(|pad| {
            let power = pad.power_info();
            battery(
                power.percentage,
                power.state == PowerLevel::Charging,
                power.state == PowerLevel::Charged,
            )
        });
        Self {
            clock: local_time().unwrap_or_else(|| "--:--".into()),
            system,
            controller,
        }
    }
}

fn battery(percent: i32, charging: bool, charged: bool) -> Option<String> {
    if (0..=100).contains(&percent) {
        Some(if charging {
            format!("{percent}%  Charging")
        } else {
            format!("{percent}%")
        })
    } else if charged {
        Some("Charged".into())
    } else {
        None
    }
}

fn local_time() -> Option<String> {
    let mut ticks = 0;
    let mut datetime = MaybeUninit::<SDL_DateTime>::uninit();
    // Each SDL call initializes its output on success.
    unsafe {
        if !SDL_GetCurrentTime(&mut ticks)
            || !SDL_TimeToDateTime(ticks, datetime.as_mut_ptr(), true)
        {
            return None;
        }
        let datetime = datetime.assume_init();
        Some(format!("{:02}:{:02}", datetime.hour, datetime.minute))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_requires_explicit_confirmation_that_defaults_to_cancel() {
        let mut menu = Menu::new(1);
        assert_eq!(menu.handle(Input::Activate), Effect::Hide);
        assert_eq!(menu.handle(Input::Click(true)), Effect::Stay);
        assert_eq!(menu.page, Page::Confirm);
        assert!(!menu.secondary);
        assert_eq!(menu.handle(Input::Activate), Effect::Stay);
        assert_eq!(menu.page, Page::Menu);
        menu.handle(Input::Click(true));
        assert_eq!(menu.handle(Input::Click(true)), Effect::CloseGame);
        assert_eq!(menu.handle(Input::Activate), Effect::Stay);
        menu.close_failed("Try again");
        assert_eq!(menu.status, Some("Try again"));
    }

    #[test]
    fn absent_batteries_are_not_invented() {
        assert_eq!(battery(-1, false, false), None);
        assert_eq!(battery(53, true, false).as_deref(), Some("53%  Charging"));
        assert_eq!(battery(0, false, false).as_deref(), Some("0%"));
    }
}
