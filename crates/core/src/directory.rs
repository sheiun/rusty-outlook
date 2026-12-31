//! People, rooms and their availability as the organization publishes them.

/// A mailbox that can receive mail or be invited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub address: String,
    /// Job title or office, to tell people with the same name apart.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Slot {
    Free,
    Tentative,
    Busy,
    Away,
    /// The calendar did not say.
    #[default]
    Unknown,
}

impl Slot {
    /// Tentative entries block a room as busy ones do.
    pub fn blocks(self) -> bool {
        matches!(self, Self::Tentative | Self::Busy | Self::Away)
    }
}

/// Consecutive slots of [`Schedule::MINUTES`] from the requested start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    pub address: String,
    pub slots: Vec<Slot>,
}

impl Schedule {
    pub const MINUTES: u32 = 15;

    /// Whether the range is free, or nothing when the calendar is not readable.
    pub fn free(&self, range: std::ops::Range<usize>) -> Option<bool> {
        let slots = self.slots.get(range).filter(|slots| !slots.is_empty())?;
        if slots.iter().any(|slot| slot.blocks()) {
            Some(false)
        } else if slots.contains(&Slot::Unknown) {
            None
        } else {
            Some(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_free_only_when_every_slot_is_known_to_be_free() {
        let schedule = Schedule {
            address: "room@example.invalid".into(),
            slots: vec![Slot::Free, Slot::Free, Slot::Tentative, Slot::Unknown],
        };
        assert_eq!(schedule.free(0..2), Some(true));
        assert_eq!(schedule.free(1..3), Some(false));
        assert_eq!(schedule.free(3..4), None);
        assert_eq!(schedule.free(0..9), None);
        assert_eq!(schedule.free(1..1), None);
    }
}
