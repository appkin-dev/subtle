//! The clipboard, borrowed to paste: the dictated text goes on it, and what was there comes
//! back once the app that is typed into has read it. Nobody waits for that: the dictation is
//! over when the keys are sent.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// How long the app gets to read the dictated text.
pub const LENT: Duration = Duration::from_millis(400);

/// The system's clipboard, text only.
pub trait Clipboard {
    /// None: there is nothing to give back. An error: there is, but it cannot be read, so
    /// the clipboard is not to be borrowed.
    fn text(&mut self) -> Result<Option<String>, String>;
    fn set(&mut self, text: &str) -> Result<(), String>;
}

struct Loan {
    /// the paste it is for
    turn: u64,
    ours: String,
    old: Option<String>,
}

#[derive(Default)]
struct State {
    turns: u64,
    loan: Option<Loan>,
}

#[derive(Default, Clone)]
pub struct Borrowed {
    state: Arc<(Mutex<State>, Condvar)>,
}

impl Borrowed {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Put `text` on the clipboard. What it returns is for `give_back`.
    pub fn lend(&self, clipboard: &mut dyn Clipboard, text: &str) -> Result<u64, String> {
        let mut state = self.lock();
        let now = clipboard.text()?;
        // Pasted again before the last text went: what the user had is what that one replaced.
        let old = match &state.loan {
            Some(loan) if now.as_deref() == Some(loan.ours.as_str()) => loan.old.clone(),
            _ => now,
        };
        clipboard.set(text)?; // refused: the last loan stands, and is given back in its time
        state.turns += 1;
        let turn = state.turns;
        state.loan = Some(Loan { turn, ours: text.to_string(), old });
        Ok(turn)
    }

    /// Put back what the user had, unless another paste has the clipboard now, or somebody
    /// else put something on it since. `keep`: the dictated text is to stay there.
    pub fn give_back(&self, clipboard: &mut dyn Clipboard, turn: u64, keep: bool) {
        let mut state = self.lock();
        let Some(loan) = state.loan.take_if(|loan| loan.turn == turn) else { return };
        if let Some(old) = loan.old.filter(|_| !keep && clipboard.text().is_ok_and(|now| now.as_deref() == Some(loan.ours.as_str()))) {
            let _ = clipboard.set(&old);
        }
        self.state.1.notify_all();
    }

    /// Wait until the clipboard is the user's again: quitting must not leave them without it.
    pub fn settle(&self) {
        let _ = self.state.1.wait_timeout_while(self.lock(), 3 * LENT, |state| state.loan.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// what it holds, and whether it refuses more
    struct Fake(Option<String>, bool);

    impl Clipboard for Fake {
        fn text(&mut self) -> Result<Option<String>, String> {
            Ok(self.0.clone())
        }

        fn set(&mut self, text: &str) -> Result<(), String> {
            if self.1 {
                return Err("another app has it".into());
            }
            self.0 = Some(text.to_string());
            Ok(())
        }
    }

    #[test]
    fn what_the_user_had_comes_back() {
        let (borrowed, mut clipboard) = (Borrowed::default(), Fake(Some("theirs".into()), false));
        let turn = borrowed.lend(&mut clipboard, "dictated").unwrap();
        assert_eq!(clipboard.0.as_deref(), Some("dictated"));
        borrowed.give_back(&mut clipboard, turn, false);
        assert_eq!(clipboard.0.as_deref(), Some("theirs"));
    }

    #[test]
    fn a_second_paste_does_not_take_the_first_text_for_theirs() {
        let (borrowed, mut clipboard) = (Borrowed::default(), Fake(Some("theirs".into()), false));
        let first = borrowed.lend(&mut clipboard, "one").unwrap();
        let second = borrowed.lend(&mut clipboard, "two").unwrap();
        borrowed.give_back(&mut clipboard, first, false);
        assert_eq!(clipboard.0.as_deref(), Some("two"), "the second app has not read it yet");
        borrowed.give_back(&mut clipboard, second, false);
        assert_eq!(clipboard.0.as_deref(), Some("theirs"));
    }

    #[test]
    fn a_paste_that_fails_leaves_the_last_one_its_loan() {
        let (borrowed, mut clipboard) = (Borrowed::default(), Fake(Some("theirs".into()), false));
        let first = borrowed.lend(&mut clipboard, "one").unwrap();
        clipboard.1 = true;
        assert!(borrowed.lend(&mut clipboard, "two").is_err());
        clipboard.1 = false;
        borrowed.give_back(&mut clipboard, first, false);
        assert_eq!(clipboard.0.as_deref(), Some("theirs"));
    }

    #[test]
    fn what_was_copied_meanwhile_stays() {
        let (borrowed, mut clipboard) = (Borrowed::default(), Fake(Some("theirs".into()), false));
        let first = borrowed.lend(&mut clipboard, "one").unwrap();
        clipboard.0 = Some("copied".into());
        borrowed.give_back(&mut clipboard, first, false);
        assert_eq!(clipboard.0.as_deref(), Some("copied"));

        // and it is what a paste in that time brings back
        borrowed.lend(&mut clipboard, "two").unwrap();
        clipboard.0 = Some("copied again".into());
        let third = borrowed.lend(&mut clipboard, "three").unwrap();
        borrowed.give_back(&mut clipboard, third, false);
        assert_eq!(clipboard.0.as_deref(), Some("copied again"));
    }

    #[test]
    fn text_that_could_not_be_typed_stays() {
        let (borrowed, mut clipboard) = (Borrowed::default(), Fake(Some("theirs".into()), false));
        let turn = borrowed.lend(&mut clipboard, "dictated").unwrap();
        borrowed.give_back(&mut clipboard, turn, true);
        assert_eq!(clipboard.0.as_deref(), Some("dictated"));
        borrowed.settle(); // nothing to wait for
    }
}
