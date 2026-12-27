// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Some drivers surface an incoming Wi-Fi Direct request while a desktop
//! legacy AP is active. A request is not proof of a scan or of identity.
//! Expose only a short-lived prompt. Never pair or accept an unknown client
//! in the background, and keep a permitted device alive until disconnection.
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows_future::{AsyncStatus, IAsyncOperation};
use windows_hotspot::{
    core::Result as WinResult,
    Devices::WiFiDirect::{
        WiFiDirectConnectionListener as Listener, WiFiDirectConnectionRequest as Request,
        WiFiDirectConnectionRequestedEventArgs as Incoming, WiFiDirectConnectionStatus as Link,
        WiFiDirectDevice as Device,
    },
    Foundation::TypedEventHandler,
};

const PROMPT_LIMIT: Duration = Duration::from_secs(18);
const ASSOCIATE_LIMIT: Duration = Duration::from_secs(12);
const STALE: &str = "本次接入请求已过期，请在手机上重新连接";

#[derive(Clone, serde::Serialize)]
pub(crate) struct Notice {
    id: u32,
    name: String,
}
struct Ticket {
    prompt: Notice,
    opened: Instant,
    answer: Option<bool>,
}

#[derive(Default)]
struct Slots {
    serial: u32,
    current: Option<Ticket>,
    disabled: bool,
}
#[derive(Clone, Default)]
pub(super) struct Consent(Arc<Mutex<Slots>>);

impl Consent {
    fn open(&self, name: String) -> bool {
        let mut slots = self.0.lock().unwrap();
        if slots.disabled || slots.current.is_some() {
            return false;
        }
        slots.serial = slots.serial.wrapping_add(1).max(1);
        slots.current = Some(Ticket {
            prompt: Notice {
                id: slots.serial,
                name: name.chars().filter(|c| !c.is_control()).take(32).collect(),
            },
            opened: Instant::now(),
            answer: None,
        });
        true
    }

    pub(super) fn view(&self) -> Option<Notice> {
        let slots = self.0.lock().unwrap();
        slots
            .current
            .as_ref()
            .filter(|t| !slots.disabled && t.answer.is_none() && t.opened.elapsed() < PROMPT_LIMIT)
            .map(|t| t.prompt.clone())
    }
    pub(super) fn decide(&self, id: u32, allow: bool) -> Result<(), String> {
        let mut slots = self.0.lock().unwrap();
        if slots.disabled {
            return Err(STALE.into());
        }
        let t = slots
            .current
            .as_mut()
            .filter(|v| {
                v.prompt.id == id && v.answer.is_none() && v.opened.elapsed() < PROMPT_LIMIT
            })
            .ok_or(STALE)?;
        t.answer = Some(allow);
        Ok(())
    }
    fn take(&self) -> Option<bool> {
        let mut slots = self.0.lock().unwrap();
        let ticket = slots.current.as_ref()?;
        let accept = if slots.disabled || ticket.opened.elapsed() >= PROMPT_LIMIT {
            false
        } else {
            ticket.answer?
        };
        slots.current = None;
        Some(accept)
    }
    pub(super) fn disable(&self) {
        self.0.lock().unwrap().disabled = true;
    }
    fn listening(&self) -> bool {
        let slots = self.0.lock().unwrap();
        !slots.disabled && slots.current.is_none()
    }
}

struct Unanswered(Option<Request>);
impl Drop for Unanswered {
    fn drop(&mut self) {
        if let Some(r) = self.0.take() {
            let _ = r.Close();
        }
    }
}

struct Opening {
    request: Unanswered,
    job: IAsyncOperation<Device>,
    started: Instant,
}
impl Opening {
    fn begin(request: Unanswered) -> WinResult<Self> {
        let id = request
            .0
            .as_ref()
            .expect("live request")
            .DeviceInformation()?
            .Id()?;
        let job = Device::FromIdAsync(&id)?;
        Ok(Self {
            request,
            job,
            started: Instant::now(),
        })
    }
}
impl Drop for Opening {
    fn drop(&mut self) {
        if matches!(self.job.Status(), Ok(AsyncStatus::Started)) {
            let _ = self.job.Cancel();
        }
    }
}

pub(super) struct Clients {
    listener: Listener,
    token: i64,
    incoming: mpsc::Receiver<Unanswered>,
    consent: Consent,
    request: Option<Unanswered>,
    joining: Option<Opening>,
    device: Option<Device>,
}

impl Clients {
    pub(super) fn attach(consent: Consent) -> WinResult<Self> {
        let listener = Listener::new()?;
        let (sender, incoming) = mpsc::sync_channel(1);
        let gate = consent.clone();
        let handler = TypedEventHandler::<Listener, Incoming>::new(move |_, args| {
            if gate.listening() {
                if let Some(evt) = args.as_ref() {
                    if let Ok(request) = evt.GetConnectionRequest() {
                        let _ = sender.try_send(Unanswered(Some(request)));
                    }
                }
            }
            Ok(())
        });
        let token = listener.ConnectionRequested(&handler)?;
        Ok(Self {
            listener,
            token,
            incoming,
            consent,
            request: None,
            joining: None,
            device: None,
        })
    }

    pub(super) fn advance(&mut self) {
        if let Some(device) = &self.device {
            if !matches!(device.ConnectionStatus(), Ok(Link::Connected)) {
                let _ = device.Close();
                self.device = None;
            }
        }
        if let Some(mut joining) = self.joining.take() {
            match joining.job.Status() {
                Ok(AsyncStatus::Started) if joining.started.elapsed() < ASSOCIATE_LIMIT => {
                    self.joining = Some(joining)
                }
                Ok(AsyncStatus::Completed) => {
                    if let Ok(device) = joining.job.GetResults() {
                        joining.request.0.take();
                        self.device = Some(device);
                    }
                }
                _ => {}
            }
        }
        if let Some(accepted) = self.consent.take() {
            if let Some(pending) = self.request.take() {
                if accepted {
                    self.joining = Opening::begin(pending).ok();
                }
            }
        }
        if let Ok(request) = self.incoming.try_recv() {
            if self.device.is_none() && self.joining.is_none() && self.request.is_none() {
                let name = request
                    .0
                    .as_ref()
                    .and_then(|r| r.DeviceInformation().ok())
                    .and_then(|d| d.Name().ok())
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                if self.consent.open(name) {
                    self.request = Some(request);
                }
            }
        }
    }
}
impl Drop for Clients {
    fn drop(&mut self) {
        self.consent.disable();
        let _ = self.listener.RemoveConnectionRequested(self.token);
        if let Some(device) = self.device.take() {
            let _ = device.Close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_latest_visible_prompt_can_be_accepted_once() {
        let gate = Consent::default();
        assert!(gate.open("手机\n".repeat(20)));
        assert!(!gate.open("other".into()));
        let old = gate.view().unwrap();
        assert_eq!(old.name.chars().count(), 32);
        assert!(!old.name.contains('\n'));
        gate.decide(old.id, false).unwrap();
        assert!(gate.view().is_none());
        assert!(gate.decide(old.id, true).is_err());
        assert_eq!(gate.take(), Some(false));
        assert!(gate.open("new".into()));
        assert!(gate.decide(old.id, true).is_err());
        let new = gate.view().unwrap();
        gate.decide(new.id, true).unwrap();
        assert_eq!(gate.take(), Some(true));
        assert_eq!(gate.take(), None);
    }
    #[test]
    fn expired_or_closed_prompt_is_not_permission() {
        let gate = Consent::default();
        gate.open(String::new());
        let old = gate.view().unwrap();
        gate.0.lock().unwrap().current.as_mut().unwrap().opened -= PROMPT_LIMIT;
        assert!(gate.view().is_none());
        assert!(gate.decide(old.id, true).is_err());
        assert_eq!(gate.take(), Some(false));
        gate.open("second".into());
        let current = gate.view().unwrap();
        gate.decide(current.id, true).unwrap();
        gate.disable();
        assert_eq!(gate.take(), Some(false));
        assert!(!gate.open("third".into()));
    }
}
