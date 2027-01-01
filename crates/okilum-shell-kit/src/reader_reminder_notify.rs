//! Reader reminder scheduling and notification state. The app supplies the
//! current time and publishes a planned notice only after saving its ledger.
use okilum_core::reminder_schedule::{self as schedule, Ledger, Notice, Policy, Reminder};
use okilum_core::tasks::Index;
use std::time::Duration;
use time::{Date, PrimitiveDateTime, Time};

/// A sleeping machine or changed clock must not leave a stale long timer.
const MAX_WAIT: Duration = Duration::from_secs(15 * 60);
const MIN_WAIT: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(5 * 60);

pub enum Plan {
    LoadLedger,
    Wake(Option<PrimitiveDateTime>),
    Save {
        ledger: Ledger,
        notice: Option<Notice>,
        wake: Option<PrimitiveDateTime>,
    },
}

#[derive(Default)]
pub struct Notifier {
    /// `None` until read from disk. Replaced only after a successful write.
    ledger: Option<Ledger>,
    busy: bool,
    /// An evaluation was requested while a read or write was in flight.
    again: bool,
    /// The watched note changed: re-import silently on the next evaluation.
    rebaseline: bool,
    generation: u64,
    /// Sorted overdue reminder IDs dismissed in the non-modal banner for this vault.
    dismissed_missed: Option<Vec<String>>,
}

impl Notifier {
    /// The watched note changed: the next evaluation re-imports silently.
    pub fn note_changed(&mut self) {
        self.rebaseline = true;
        self.reset_banner();
    }

    pub fn reset_banner(&mut self) {
        self.dismissed_missed = None;
    }

    pub fn defer_if_busy(&mut self) -> bool {
        if self.busy {
            self.again = true;
        }
        self.busy
    }

    pub fn plan(
        &mut self,
        index: &Index,
        note: &str,
        notify_at: Time,
        now: PrimitiveDateTime,
    ) -> Plan {
        let Some(ledger) = &self.ledger else {
            self.busy = true;
            return Plan::LoadLedger;
        };
        let reminders = schedule::reminders(&index.note_tasks(note));
        let policy = Policy {
            notify_at,
            ..Policy::default()
        };
        let mut next = ledger.clone();
        if std::mem::take(&mut self.rebaseline) {
            next.rebaseline();
        }
        let notice = schedule::evaluate(&reminders, &mut next, now, &policy);
        let wake = schedule::next_wake(&reminders, &next, now, &policy);
        if &next == ledger {
            return Plan::Wake(wake);
        }
        self.busy = true;
        Plan::Save {
            ledger: next,
            notice,
            wake,
        }
    }

    pub fn finish_load(&mut self, ledger: Ledger) {
        self.busy = false;
        self.again = false;
        self.ledger = Some(ledger);
    }

    pub fn finish_save(&mut self, saved: Option<Ledger>) {
        self.busy = false;
        if let Some(ledger) = saved {
            self.ledger = Some(ledger);
        }
    }

    pub fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    pub fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    pub fn banner_ids(&self, overdue: &[Reminder]) -> Option<Vec<String>> {
        if overdue.is_empty() {
            return None;
        }
        let ids: Vec<_> = overdue.iter().map(|reminder| reminder.id.clone()).collect();
        (self.dismissed_missed.as_ref() != Some(&ids)).then_some(ids)
    }

    pub fn dismiss_banner(&mut self, ids: Vec<String>) {
        self.dismissed_missed = Some(ids);
    }

    pub fn arm_wake(
        &mut self,
        wake: Option<PrimitiveDateTime>,
        now: PrimitiveDateTime,
    ) -> (u64, Duration) {
        self.generation += 1;
        let delay = match wake {
            Some(wake) => Duration::try_from(wake - now).unwrap_or(MIN_WAIT),
            // Nothing pending here; a non-owner re-checks in case it must take over.
            None => RETRY,
        }
        .clamp(MIN_WAIT, MAX_WAIT);
        (self.generation, delay)
    }

    pub fn wake_is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

/// Overdue unchecked reminders in the configured note, sorted by due date.
pub fn overdue_reminders(index: &Index, note: &str, today: Date) -> Vec<Reminder> {
    let mut overdue: Vec<_> = schedule::reminders(&index.note_tasks(note))
        .into_iter()
        .filter(|reminder| reminder.due < today)
        .collect();
    overdue.sort_by(|a, b| a.due.cmp(&b.due).then_with(|| a.id.cmp(&b.id)));
    overdue
}
