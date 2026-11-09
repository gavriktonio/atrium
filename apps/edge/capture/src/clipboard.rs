//! The clipboard fallback, shared by every OS: save the clipboard, send the
//! copy shortcut, wait for the clipboard to change, read the text and put
//! the old contents back. Each OS supplies its [`Pasteboard`] and [`Keys`].

use std::time::{Duration, Instant};

use crate::Result;

pub trait Pasteboard {
    /// Everything on the clipboard, in every format.
    type Saved;
    /// Increases whenever the clipboard's contents change.
    fn change_count(&self) -> i64;
    fn save(&self) -> Self::Saved;
    fn restore(&self, saved: Self::Saved);
    fn read_text(&self) -> Option<String>;
}

pub trait Keys {
    /// Sends the copy shortcut (⌘C, Ctrl+C) to the frontmost app.
    fn send_copy(&self) -> Result<()>;
}

/// Copies the selection through the clipboard. Returns `None` when the
/// clipboard did not change within `wait` (nothing selected, or the app
/// ignored the shortcut); the clipboard is left untouched then.
pub fn copy_selection<P: Pasteboard>(
    pasteboard: &P,
    keys: &dyn Keys,
    wait: Duration,
) -> Result<Option<String>> {
    let before = pasteboard.change_count();
    let saved = pasteboard.save();
    keys.send_copy()?;
    let deadline = Instant::now() + wait;
    while pasteboard.change_count() == before {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Some apps write the clipboard in steps; give them a moment.
    std::thread::sleep(Duration::from_millis(20));
    let text = pasteboard.read_text();
    pasteboard.restore(saved);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct FakeBoard {
        count: RefCell<i64>,
        contents: RefCell<String>,
    }

    impl Pasteboard for FakeBoard {
        type Saved = String;
        fn change_count(&self) -> i64 {
            *self.count.borrow()
        }
        fn save(&self) -> String {
            self.contents.borrow().clone()
        }
        fn restore(&self, saved: String) {
            *self.contents.borrow_mut() = saved;
            *self.count.borrow_mut() += 1;
        }
        fn read_text(&self) -> Option<String> {
            Some(self.contents.borrow().clone())
        }
    }

    /// Copies `selection` onto the board, or does nothing when `None`.
    struct FakeKeys<'a> {
        board: &'a FakeBoard,
        selection: Option<&'a str>,
    }

    impl Keys for FakeKeys<'_> {
        fn send_copy(&self) -> Result<()> {
            if let Some(s) = self.selection {
                *self.board.contents.borrow_mut() = s.to_owned();
                *self.board.count.borrow_mut() += 1;
            }
            Ok(())
        }
    }

    #[test]
    fn copies_the_selection_and_restores_the_clipboard() {
        let board = FakeBoard::default();
        *board.contents.borrow_mut() = "user's clipboard".into();
        let keys = FakeKeys {
            board: &board,
            selection: Some("selected"),
        };
        let got = copy_selection(&board, &keys, Duration::from_millis(100)).unwrap();
        assert_eq!(got.as_deref(), Some("selected"));
        assert_eq!(*board.contents.borrow(), "user's clipboard");
    }

    #[test]
    fn nothing_selected_leaves_the_clipboard_alone() {
        let board = FakeBoard::default();
        *board.contents.borrow_mut() = "user's clipboard".into();
        let keys = FakeKeys {
            board: &board,
            selection: None,
        };
        let got = copy_selection(&board, &keys, Duration::from_millis(30)).unwrap();
        assert_eq!(got, None);
        assert_eq!(*board.count.borrow(), 0);
    }
}
