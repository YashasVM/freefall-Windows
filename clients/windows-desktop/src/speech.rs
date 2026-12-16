//! Local, opt-in spoken replies. Only the controller can enqueue a reply.
//! Keep SAPI on its own COM apartment and never wait for playback on the UI.
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex, MutexGuard, OnceLock},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter};
use windows::{
    Win32::{
        Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPRS_DONE, SPVOICESTATUS, SpVoice},
        System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
    },
    core::PCWSTR,
};
use zeroize::Zeroizing;

const UNAVAILABLE: &str =
    "Windows could not speak this reply. Check the default playback device and installed Windows speech voice.";
const FLAGS: u32 = (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32;

#[derive(Default)]
struct Queue {
    enabled: bool,
    generation: u64,
    waiting: VecDeque<Zeroizing<String>>,
}

impl Queue {
    fn push(&mut self, text: &str) {
        if !self.enabled || text.trim().is_empty() {
            return;
        }
        if self.waiting.len() == 8 {
            self.waiting.pop_front();
        }
        self.waiting.push_back(Zeroizing::new(
            text.trim()
                .chars()
                .take(8000)
                .map(|c| if c == '\0' { ' ' } else { c })
                .collect(),
        ));
    }

    fn purge(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.waiting.clear();
    }
}

trait Voice {
    fn start(&self, text: &[u16]) -> windows::core::Result<()>;
    fn done(&self) -> windows::core::Result<bool>;
    fn purge(&self) -> windows::core::Result<()>;
}

impl Voice for ISpVoice {
    fn start(&self, text: &[u16]) -> windows::core::Result<()> {
        assert_eq!(text.last(), Some(&0));
        // SAFETY: the worker owns this apartment. The NUL-terminated slice
        // stays live during playback. Never interpret XML or file names.
        unsafe { self.Speak(PCWSTR(text.as_ptr()), FLAGS, None) }
    }

    fn done(&self) -> windows::core::Result<bool> {
        let mut status = SPVOICESTATUS::default();
        // SAFETY: status is initialized. We do not request a bookmark.
        unsafe { self.GetStatus(&mut status, std::ptr::null_mut())? };
        status.hrLastResult.ok()?;
        Ok(status.dwRunningState == SPRS_DONE.0 as u32)
    }

    fn purge(&self) -> windows::core::Result<()> {
        // SAFETY: SAPI accepts null text to purge asynchronous playback.
        unsafe { self.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None) }
    }
}

#[derive(Default)]
struct Player {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Player {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn play(&self, app: &AppHandle) {
        loop {
            let mut queue = self.lock();
            while queue.waiting.is_empty() {
                queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
            let generation = queue.generation;
            let text = queue.waiting.pop_front().unwrap();
            drop(queue);
            let _ = app.emit_to("main", "playback", "speaking");
            // A fresh voice follows device changes and lets a later reply
            // recover if the audio service was unavailable.
            let result = self.render(&text, generation);
            if result.is_err() {
                let mut queue = self.lock();
                if queue.generation == generation {
                    queue.purge();
                }
                drop(queue);
                let _ = app.emit_to("main", "playback", UNAVAILABLE);
            } else if self.lock().waiting.is_empty() {
                let _ = app.emit_to("main", "playback", "idle");
            }
        }
    }

    fn render(&self, text: &str, generation: u64) -> windows::core::Result<()> {
        // SAFETY: this is a dedicated worker. The COM object is released
        // before balancing each successful CoInitializeEx on this thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let result = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_INPROC_SERVER)
                .and_then(|voice| self.speak(&voice, text, generation));
            CoUninitialize();
            result
        }
    }

    fn speak(&self, voice: &impl Voice, text: &str, generation: u64) -> windows::core::Result<()> {
        let wide = Zeroizing::new(text.encode_utf16().chain([0]).collect::<Vec<_>>());
        if self.lock().generation != generation {
            return Ok(());
        }
        voice.start(&wide)?;
        loop {
            if self.lock().generation != generation {
                return voice.purge();
            }
            match voice.done() {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => {
                    let _ = voice.purge();
                    return Err(error);
                }
            }
            // A Stop wakes this immediately, including during a long utterance.
            drop(
                self.wake
                    .wait_timeout_while(self.lock(), Duration::from_millis(40), |q| q.generation == generation),
            );
        }
    }
}

static PLAYER: OnceLock<Player> = OnceLock::new();

pub fn setup(app: AppHandle, enabled: bool) -> Result<(), String> {
    let player = PLAYER.get_or_init(Player::default);
    player.lock().enabled = enabled;
    thread::Builder::new()
        .name("freefall-speech".into())
        .spawn(move || player.play(&app))
        .map(|_| ())
        .map_err(|_| UNAVAILABLE.to_owned())
}

pub fn enable(enabled: bool) {
    if let Some(player) = PLAYER.get() {
        let mut queue = player.lock();
        queue.enabled = enabled;
        if !enabled {
            queue.purge();
            player.wake.notify_one();
        }
    }
}

pub fn reply(text: &str) {
    if let Some(player) = PLAYER.get() {
        player.lock().push(text);
        player.wake.notify_one();
    }
}

pub fn stop() {
    if let Some(player) = PLAYER.get() {
        player.lock().purge();
        player.wake.notify_one();
    }
}

#[tauri::command]
pub fn silence() {
    stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_during_a_reply_purges_it_and_blocks_stale_work() {
        use std::cell::Cell;

        struct Fake<'a> {
            player: &'a Player,
            starts: Cell<usize>,
            purges: Cell<usize>,
        }
        impl Voice for Fake<'_> {
            fn start(&self, text: &[u16]) -> windows::core::Result<()> {
                assert_eq!(text.last(), Some(&0));
                self.starts.set(self.starts.get() + 1);
                Ok(())
            }
            fn done(&self) -> windows::core::Result<bool> {
                self.player.lock().purge();
                Ok(false)
            }
            fn purge(&self) -> windows::core::Result<()> {
                self.purges.set(self.purges.get() + 1);
                Ok(())
            }
        }

        let player = Player::default();
        let fake = Fake {
            player: &player,
            starts: Cell::default(),
            purges: Cell::default(),
        };
        player.speak(&fake, "current", 0).unwrap();
        player.speak(&fake, "stale", 0).unwrap();
        assert_eq!(fake.starts.get(), 1);
        assert_eq!(fake.purges.get(), 1);
    }

    #[test]
    fn defaults_off_and_stop_invalidates_playback_and_every_waiting_reply() {
        let mut queue = Queue::default();
        queue.push("private");
        assert!(queue.waiting.is_empty());
        queue.enabled = true;
        let started = queue.generation;
        for n in 0..20 {
            queue.push(&n.to_string());
        }
        assert_eq!(queue.waiting.len(), 8);
        assert_eq!(queue.waiting.front().unwrap().as_str(), "12");
        queue.purge();
        assert_ne!(queue.generation, started);
        assert!(queue.waiting.is_empty());
    }

    #[test]
    fn treats_reply_as_plain_text_and_caps_its_length() {
        let mut queue = Queue {
            enabled: true,
            ..Default::default()
        };
        queue.push("  ");
        queue.push("<audio src='example'/>\0hi");
        queue.push(&"❤".repeat(9000));
        assert_eq!(queue.waiting.len(), 2);
        assert_eq!(queue.waiting[0].as_str(), "<audio src='example'/> hi");
        assert_eq!(queue.waiting[1].chars().count(), 8000);
        assert_eq!(FLAGS, 17);
    }
}
