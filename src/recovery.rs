//! Recover text as an untitled document. Never persist a file authority or
//! reopen a pathname. Only the writer of a checkpoint can replace or clear it.
use appcore::viewkit::dispatch::UiSubscription;
use std::{
    cell::Cell,
    io,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

const LIMIT: usize = 8 * 1024 * 1024;
const NAME: &str = "draft-v1";

#[cfg(target_os = "mochios")]
struct Store;
#[cfg(target_os = "mochios")]
impl Store {
    fn load(&self) -> io::Result<Option<Vec<u8>>> {
        appcore::ApplicationData::open()?.read(NAME, LIMIT)
    }
    fn swap(&self, expected: Option<&[u8]>, next: &[u8]) -> io::Result<bool> {
        appcore::ApplicationData::open()?.replace_if_unchanged(NAME, LIMIT, expected, next)
    }
}

#[cfg(not(target_os = "mochios"))]
struct Store(std::path::PathBuf);
#[cfg(not(target_os = "mochios"))]
impl Store {
    fn load(&self) -> io::Result<Option<Vec<u8>>> {
        use std::io::Read;
        match std::fs::File::open(self.0.join(NAME)) {
            Ok(f) => {
                let mut bytes = Vec::new();
                f.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
                if bytes.len() > LIMIT {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Ok(Some(bytes))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn swap(&self, expected: Option<&[u8]>, next: &[u8]) -> io::Result<bool> {
        use std::{
            fs,
            io::Write,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(self.0.join("recovery.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        if self.load()?.as_deref() != expected {
            return Ok(false);
        }
        let temp = self.0.join(format!(".draft-{}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            file.write_all(next)?;
            file.sync_all()?;
            fs::rename(&temp, self.0.join(NAME))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map(|_| true)
    }
}

fn busy(result: &io::Result<bool>) -> bool {
    matches!(result, Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted))
}

#[derive(Default)]
struct Pending {
    text: Option<Vec<u8>>,
    closing: bool,
    flush: bool,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Checkpoint {
    #[default]
    Current,
    Retrying,
    ReadOnly,
    Failed,
}

#[derive(Default)]
struct Queue {
    pending: Mutex<Pending>,
    wake: Condvar,
    checkpoint: Mutex<Checkpoint>,
}
pub struct Recovery {
    _updates: Option<UiSubscription>,
    queue: Arc<Queue>,
    worker: std::cell::RefCell<Option<thread::JoinHandle<()>>>,
    last: Cell<Option<(u64, bool)>>,
    restored: Cell<bool>,
    oversized: Cell<bool>,
}
impl Recovery {
    pub fn start(allow_restore: bool) -> Result<(Self, Option<String>), io::ErrorKind> {
        #[cfg(target_os = "mochios")]
        let store = Store;
        #[cfg(not(target_os = "mochios"))]
        let store = Store(
            std::path::PathBuf::from(std::env::var_os("MOCHIOS_PREVIEW_CONFIG_ROOT").ok_or(io::ErrorKind::NotFound)?).join("edit"),
        );
        Self::open(store, allow_restore).map_err(|error| error.kind())
    }
    fn open(store: Store, allow_restore: bool) -> io::Result<(Self, Option<String>)> {
        Self::open_with_interval(store, allow_restore, Duration::from_millis(450))
    }

    fn open_with_interval(
        store: Store,
        allow_restore: bool,
        interval: Duration,
    ) -> io::Result<(Self, Option<String>)> {
        let mut previous = store.load()?;
        let occupied = previous.as_ref().is_some_and(|v| !v.is_empty());
        if occupied && !allow_restore {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let draft = if occupied {
            Some(
                String::from_utf8(previous.clone().unwrap())
                    .map_err(|_| io::ErrorKind::InvalidData)?,
            )
        } else {
            None
        };
        let queue = Arc::new(Queue::default());
        let q = queue.clone();
        let updates = UiSubscription::new(|| {}).ok();
        let notifier = updates.as_ref().map(UiSubscription::notifier);
        let worker = thread::Builder::new().name("draft".into()).spawn(move || {
            let report = |status| {
                let previous = std::mem::replace(&mut *q.checkpoint.lock().unwrap(), status);
                if previous != status && let Some(ui) = &notifier {
                    ui.notify();
                }
            };
            loop {
                let mut state = q.pending.lock().unwrap();
                while state.text.is_none() && !state.closing {
                    state = q.wake.wait(state).unwrap();
                }
                if !state.closing && !state.flush {
                    state = q
                        .wake
                        .wait_timeout_while(state, interval, |s| !s.closing && !s.flush)
                        .unwrap()
                        .0;
                }
                // Consume the flush once. A busy store must still back off.
                state.flush = false;
                let closing = state.closing;
                let next = if closing {
                    Vec::new()
                } else {
                    state.text.take().unwrap()
                };
                drop(state);
                if previous.as_deref().unwrap_or_default() != next {
                    let mut result = store.swap(previous.as_deref(), &next);
                    if closing {
                        // Bound shutdown even if another process keeps the lock.
                        for _ in 0..5 {
                            if !busy(&result) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(20));
                            result = store.swap(previous.as_deref(), &next);
                        }
                    } else if busy(&result) {
                        // Retry on the next checkpoint interval. A newer edit
                        // (including a clear after save) always wins.
                        let mut state = q.pending.lock().unwrap();
                        if !state.closing && state.text.is_none() {
                            state.text = Some(next);
                        }
                        drop(state);
                        report(Checkpoint::Retrying);
                        continue;
                    }
                    match result {
                        Ok(true) => {
                            previous = Some(next);
                            report(Checkpoint::Current);
                        }
                        Err(e) if e.kind() == io::ErrorKind::ReadOnlyFilesystem => {
                            report(Checkpoint::ReadOnly);
                        }
                        _ => report(Checkpoint::Failed),
                    }
                } else if !closing && *q.checkpoint.lock().unwrap() != Checkpoint::Current {
                    // Undo can return to the last checkpoint. Another window
                    // may have replaced it while we were waiting for the lock.
                    if matches!(store.load(), Ok(bytes) if bytes == previous) {
                        report(Checkpoint::Current);
                    } else {
                        report(Checkpoint::Failed);
                    }
                }
                if closing {
                    break;
                }
            }
        })?;
        Ok((
            Self {
                _updates: updates,
                queue,
                worker: std::cell::RefCell::new(Some(worker)),
                last: Cell::new(None),
                restored: Cell::new(occupied),
                oversized: Cell::new(false),
            },
            draft,
        ))
    }
    pub fn observe(&self, editor: &super::TextEditorInteractionState, dirty: bool) {
        let key = (editor.revision(), dirty);
        if self.last.replace(Some(key)) == Some(key) {
            return;
        }
        if !dirty {
            self.restored.set(false);
        }
        let next = if dirty {
            editor.with_value(|v| (v.len() <= LIMIT).then(|| v.as_bytes().to_vec()))
        } else {
            Some(Vec::new())
        };
        // A previous background write can finish after the latest edit.
        // Its result says nothing about whether the current text fits.
        self.oversized.set(next.is_none());
        if let Some(bytes) = next {
            self.submit(bytes, !dirty);
        }
    }
    fn submit(&self, bytes: Vec<u8>, flush: bool) {
        let mut state = self.queue.pending.lock().unwrap();
        // Retire the old checkpoint without waiting for the typing interval.
        // A newer edit can supersede the clear and inherits its urgency.
        state.flush |= flush;
        state.text = Some(bytes);
        drop(state);
        self.queue.wake.notify_one();
    }
    pub fn status(&self, lang: super::Language) -> &'static str {
        if self.oversized.get() {
            lang.text(
                "Over 8 MiB · Save manually to keep recent edits",
                "8 MiBを超えたため自動復元できません。手動で保存してください",
            )
        } else {
            match *self.queue.checkpoint.lock().unwrap() {
                Checkpoint::Retrying => lang.text(
                    "Retrying draft save…",
                    "下書きの保存を再試行中…",
                ),
                Checkpoint::ReadOnly => lang.text(
                    "Read-only drive · Recent edits are not backed up",
                    "読み取り専用のため、変更は復元用の下書きに残りません",
                ),
                Checkpoint::Failed => lang.text(
                    "Draft not saved · Save As to keep changes",
                    "下書きを保存できません。名前を付けて保存してください",
                ),
                Checkpoint::Current if self.restored.get() => lang.text(
                    "Draft recovered as an unsaved document",
                    "下書きを未保存の書類として復元しました",
                ),
                Checkpoint::Current => "",
            }
        }
    }
    pub fn close(&self) {
        self.queue.pending.lock().unwrap().closing = true;
        self.queue.wake.notify_one();
        if let Some(worker) = self.worker.borrow_mut().take() {
            let _ = worker.join();
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn invalid_draft_is_preserved_and_reported() {
        let dir = std::env::temp_dir().join(format!("edit-invalid-{}", std::process::id()));
        let store = Store(dir.clone());
        assert!(store.swap(None, &[0xff, 0xfe]).unwrap());
        let error = Recovery::open(Store(dir.clone()), true).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(store.load().unwrap().unwrap(), [0xff, 0xfe]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_retires_the_restored_draft_before_the_next_typing_interval() {
        use super::super::TextEditorInteractionState;
        let dir = std::env::temp_dir().join(format!("edit-clear-{}", std::process::id()));
        let store = Store(dir.clone());
        assert!(store.swap(None, b"restored").unwrap());
        let (session, draft) = Recovery::open_with_interval(
            Store(dir.clone()), true, Duration::from_secs(60),
        ).unwrap();
        let editor = TextEditorInteractionState::new();
        editor.set_value(draft.unwrap());
        session.observe(&editor, true);
        // Selecting and deleting all text is still an ordinary edit.
        editor.set_value("");
        session.observe(&editor, true);
        {
            let state = session.queue.pending.lock().unwrap();
            assert!(!state.flush);
            assert_eq!(state.text.as_deref(), Some(&[][..]));
        }
        editor.set_value("saved contents");
        session.observe(&editor, true);
        session.observe(&editor, false);
        for _ in 0..100 {
            if store.load().unwrap().unwrap().is_empty() { break; }
            thread::sleep(Duration::from_millis(20));
        }
        let before_close = store.load().unwrap();
        session.close();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(before_close, Some(Vec::new()));
    }

    #[test]
    fn busy_checkpoint_retries_without_another_keystroke() {
        check_retry("idle", None, b"last edit");
    }

    #[test]
    fn newer_text_supersedes_a_busy_checkpoint() {
        check_retry("changed", Some(b"newer"), b"newer");
    }

    #[test]
    fn undo_after_a_failed_write_checks_the_stored_copy_before_clearing_the_warning() {
        for replaced in [false, true] {
            let dir = std::env::temp_dir().join(format!("edit-undo-{replaced}-{}", std::process::id()));
            let store = Store(dir.clone());
            assert!(store.swap(None, b"saved").unwrap());
            let (session, _) = Recovery::open(Store(dir.clone()), true).unwrap();
            if replaced {
                assert!(store.swap(Some(b"saved"), b"another window").unwrap());
            }
            *session.queue.checkpoint.lock().unwrap() = Checkpoint::Retrying;
            session.submit(b"saved".to_vec(), false);
            for _ in 0..100 {
                if *session.queue.checkpoint.lock().unwrap() != Checkpoint::Retrying {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
            let status = *session.queue.checkpoint.lock().unwrap();
            session.close();
            assert_eq!(status, if replaced { Checkpoint::Failed } else { Checkpoint::Current });
            if replaced {
                assert_eq!(store.load().unwrap().unwrap(), b"another window");
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    fn check_retry(case: &str, update: Option<&[u8]>, expected: &[u8]) {
        let dir = std::env::temp_dir().join(format!("edit-busy-{case}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let lock = std::fs::File::create(dir.join("recovery.lock")).unwrap();
        lock.lock().unwrap();
        let (session, _) = Recovery::open(Store(dir.clone()), true).unwrap();
        session.submit(b"last edit".to_vec(), false);
        for _ in 0..100 {
            if *session.queue.checkpoint.lock().unwrap() == Checkpoint::Retrying {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        assert!(*session.queue.checkpoint.lock().unwrap() == Checkpoint::Retrying);
        if let Some(bytes) = update {
            session.submit(bytes.to_vec(), false);
        }
        drop(lock);
        for _ in 0..100 {
            if *session.queue.checkpoint.lock().unwrap() == Checkpoint::Current {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let saved = Store(dir.clone()).load().unwrap();
        session.close();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(saved.as_deref(), Some(expected));
    }

    #[test]
    fn a_completed_older_checkpoint_cannot_hide_the_size_limit() {
        use crate::{Language, TextEditorInteractionState};
        let dir = std::env::temp_dir().join(format!("edit-limit-{}", std::process::id()));
        // Hold the store's real publication lock so the older write cannot
        // complete until the current edit has crossed the recovery limit.
        std::fs::create_dir(&dir).unwrap();
        let lock = std::fs::File::create(dir.join("recovery.lock")).unwrap();
        lock.lock().unwrap();
        let (session, _) = Recovery::open(Store(dir.clone()), true).unwrap();
        let editor = TextEditorInteractionState::new();
        // A successful publication clears this earlier failure indicator.
        *session.queue.checkpoint.lock().unwrap() = Checkpoint::Failed;
        editor.set_value("first");
        session.observe(&editor, true);
        editor.set_value("x".repeat(LIMIT + 1));
        session.observe(&editor, true);
        drop(lock);
        for _ in 0..100 {
            if *session.queue.checkpoint.lock().unwrap() == Checkpoint::Current {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(*session.queue.checkpoint.lock().unwrap() == Checkpoint::Current);
        assert_eq!(Store(dir.clone()).load().unwrap().unwrap(), b"first");
        assert!(session.status(Language::Japanese).contains("8 MiB"));
        editor.set_value("short");
        session.observe(&editor, true);
        assert_eq!(session.status(Language::Japanese), "");
        session.close();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn killed_writer_recovers_the_last_published_text() {
        const CHILD: &str = "EDIT_RECOVERY_TEST_CHILD";
        if let Some(path) = std::env::var_os(CHILD) {
            let (session, _) = Recovery::open(Store(path.into()), true).unwrap();
            session.submit("古い".as_bytes().to_vec(), false);
            session.submit("新しい下書き".as_bytes().to_vec(), false);
            std::thread::sleep(Duration::from_secs(10));
            session.close();
            return;
        }
        let dir = std::env::temp_dir().join(format!("edit-crash-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("recovery::tests::killed_writer_recovers_the_last_published_text")
            .env(CHILD, &dir)
            .spawn()
            .unwrap();
        let store = Store(dir.clone());
        for _ in 0..100 {
            if store.load().unwrap().as_deref() == Some("新しい下書き".as_bytes()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let (session, text) = Recovery::open(Store(dir.clone()), true).unwrap();
        assert_eq!(text.as_deref(), Some("新しい下書き"));
        session.close();
        assert!(store.load().unwrap().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn recover_as_untitled_and_only_clear_owned_data() {
        let dir = std::env::temp_dir().join(format!("edit-recovery-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let store = Store(dir.clone());
        let text = "下書き".as_bytes();
        assert!(store.swap(None, text).unwrap());
        assert!(Recovery::open(Store(dir.clone()), false).is_err());
        let (session, draft) = Recovery::open(Store(dir.clone()), true).unwrap();
        assert_eq!(draft.as_deref(), Some("下書き"));
        assert!(store.swap(Some(text), b"newer").unwrap());
        session.close();
        assert_eq!(store.load().unwrap().unwrap(), b"newer");
        let (session, _) = Recovery::open(Store(dir.clone()), true).unwrap();
        session.close();
        assert!(store.load().unwrap().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
