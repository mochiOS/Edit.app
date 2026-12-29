use std::io::Write as _;
use appcore::viewkit::theme::component_metrics::editor as ui_size;
mod line_endings;
mod preferences;
mod recovery;
mod preview;

use line_endings::{LineEndings, SaveError};

use std::cell::{Cell, RefCell};
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use appcore::viewkit::event::{EventContext, EventResult, ViewEvent};
use appcore::viewkit::view::{Constraints, MeasureContext, PaintContext};
use appcore::{localization::Language, prelude::*};
use preferences::EditorPreferences;

struct EditApp {
    recovery: Result<Rc<recovery::Recovery>, std::io::ErrorKind>,
    editor: TextEditorInteractionState,
    document: DocumentController,
    preferences: EditorPreferenceModel,
    settings_visible: State<bool>,
    launch_name: Option<String>,
    language: Language,
}

impl App for EditApp {
    type Body = ApplicationMenuBar<EditView>;

    fn new() -> Self {
        let mut document = DocumentIdentity::from_arguments();
        let startup_path = document.path.take();
        let launch_name = startup_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let editor = TextEditorInteractionState::new();
        if let Some(contents) = document.contents.take() {
            editor.set_value(contents);
        }
        let preferences = EditorPreferenceModel::load();
        let document = make_document_controller(document, editor.clone());
        let recovery = recovery::Recovery::start(startup_path.is_none()).map(|(session, draft)| {
            if let Some(text) = draft { editor.set_value(text); }
            Rc::new(session)
        });
        if let Some(path) = startup_path {
            document.open_path(path);
        }
        Self {
            recovery,
            editor,
            document,
            preferences,
            settings_visible: State::new(false),
            launch_name,
            language: Language::current(),
        }
    }

    fn window(&self) -> WindowOptions {
        let info = self.document.info();
        let name = if info.path.is_none() && info.display_name == "Untitled" {
            self.launch_name
                .as_deref()
                .filter(|_| self.document.is_busy())
                .unwrap_or_else(|| self.language.text("Untitled", "名称未設定"))
        } else {
            &info.display_name
        };
        WindowOptions::new(format!("{name} — Edit"))
            .size_profile(appcore::viewkit::app::WindowProfile::Document)
            .resizable(true)
    }

    fn body(&self, _context: &ViewContext) -> Self::Body {
        self.editor_window()
    }

    fn handle_platform_message_with_handles(
        &mut self,
        message: &[u8],
        handles: &mut [appcore::viewkit::platform::PlatformFileHandle],
    ) -> bool {
        match appcore::document::decode_open_message(message, handles) {
            Ok(Some(document)) => {
                if let Err(error) = self
                    .document
                    .open_file(DocumentFile::from_received(document))
                {
                    Alert::new().present_error(
                        self.language.text(
                            "The document could not be opened.",
                            "書類を開けませんでした。",
                        ),
                        error,
                    );
                }
                true
            }
            Ok(None) => false,
            Err(error) => {
                Alert::new().present_error(
                    self.language.text(
                        "The document could not be opened.",
                        "書類を開けませんでした。",
                    ),
                    match self.language {
                        Language::English => format!("Invalid document delivery: {error:?}"),
                        Language::Japanese => format!("受け取った書類を処理できません: {error:?}"),
                    },
                );
                true
            }
        }
    }

    fn close_requested(&mut self) -> bool {
        self.close_with(request_quit)
    }
    fn close_requested_for_window(&mut self, window: WindowId) -> bool {
        self.close_with(move || appcore::viewkit::close_window(window))
    }
}

impl EditApp {
    fn close_with(&self, action: impl Fn() + 'static) -> bool {
        let recovery = self.recovery.clone();
        let approved = self.document.request_close_with(move || {
            if let Ok(session) = &recovery { session.close(); }
            action();
        });
        if approved && let Ok(session) = &self.recovery { session.close(); }
        approved
    }

    fn editor_window(&self) -> ApplicationMenuBar<EditView> {
        let mut view = EditView::new(
            self.editor.clone(),
            self.document.clone(),
            self.preferences.clone(),
            self.settings_visible.clone(),
            self.language,
        );

        view.recovery = self.recovery.clone();
        let open_document = self.document.clone();
        let save_document = self.document.clone();
        let save_as_document = self.document.clone();

        let find_state = Rc::clone(&view.find_state);
        let find_field = view.find_field_state.clone();
        let show_find_state = Rc::clone(&view.find_state);
        let show_find_field = view.find_field_state.clone();
        let find_checked = Rc::clone(&view.find_state);

        let settings_visible = self.settings_visible.clone();
        let view_settings_visible = self.settings_visible.clone();

        let language = self.language;
        ApplicationMenuBar::new(view)
            .menu(
                ApplicationMenu::new(language.text("File", "ファイル"))
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Open…", "開く…"),
                            move || open_document.open(),
                        )
                        .shortcut(MenuShortcut::command('o', "Ctrl+O")),
                    )
                    .separator()
                    .item(
                        ApplicationMenuItem::new(language.text("Save", "保存"), move || {
                            let _ = save_document.request_save();
                        })
                        .shortcut(MenuShortcut::command('s', "Ctrl+S")),
                    )
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Save As…", "名前を付けて保存…"),
                            move || save_as_document.save_as(),
                        )
                        .shortcut(MenuShortcut::command('s', "Ctrl+Shift+S").shift()),
                    )
                    .separator()
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Close", "閉じる"),
                            request_close_key_window,
                        )
                        .shortcut(MenuShortcut::command('w', "Ctrl+W")),
                    )
                    .separator()
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Quit Edit", "Editを終了"),
                            request_quit,
                        )
                        .shortcut(MenuShortcut::command('q', "Ctrl+Q")),
                    ),
            )
            .menu(
                ApplicationMenu::standard_edit()
                    .separator()
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Find…", "検索…"),
                            move || {
                                let mut state = find_state.borrow_mut();
                                state.visible = true;
                                state.request_focus(EditFocus::Find);
                                find_field.set_focused(true);
                            },
                        )
                        .shortcut(MenuShortcut::command('f', "Ctrl+F")),
                    )
                    .separator()
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Settings…", "設定…"),
                            move || settings_visible.set(true),
                        )
                        .shortcut(MenuShortcut::command(',', "Ctrl+,")),
                    ),
            )
            .menu(
                ApplicationMenu::new(language.text("View", "表示"))
                    .item(
                        ApplicationMenuItem::new(
                            language.text("Show Find Bar", "検索バーを表示"),
                            move || {
                                let visible = !show_find_state.borrow().visible;
                                let mut state = show_find_state.borrow_mut();
                                state.visible = visible;
                                state.request_focus(if visible {
                                    EditFocus::Find
                                } else {
                                    EditFocus::Editor
                                });
                                show_find_field.set_focused(visible);
                            },
                        )
                        .checked_when(move || find_checked.borrow().visible),
                    )
                    .item(ApplicationMenuItem::new(
                        language.text("Editor Settings…", "エディタの設定…"),
                        move || view_settings_visible.set(true),
                    )),
            )
    }
}

#[derive(Clone)]
struct DocumentIdentity {
    file_type: &'static str,
    encoding: &'static str,
    contents: Option<String>,
    path: Option<PathBuf>,
    writes_bom: bool,
    can_save: bool,
}

impl DocumentIdentity {
    fn from_arguments() -> Self {
        let path = std::env::args_os()
            .skip(1)
            .map(PathBuf::from)
            .find(|argument| {
                let value = argument.to_string_lossy();
                !value.is_empty()
                    && !value.starts_with("--")
                    && !value.starts_with("__MNU_")
                    && !value.bytes().all(|byte| byte.is_ascii_digit())
            });
        let Some(path) = path else {
            return Self {
                file_type: "Plain Text",
                encoding: "UTF-8",
                contents: None,
                path: None,
                writes_bom: false,
                can_save: false,
            };
        };

        let file_type = file_type_for_path(&path);
        Self {
            file_type,
            encoding: "UTF-8",
            contents: None,
            path: Some(path),
            writes_bom: false,
            can_save: false,
        }
    }
}

#[derive(Clone)]
struct EditorPreferenceModel {
    line_wrap: State<bool>,
    show_line_count: State<bool>,
    font_size: State<f32>,
    persisted: Rc<RefCell<EditorPreferences>>,
    save_error: Rc<RefCell<Option<String>>>,
}

impl EditorPreferenceModel {
    fn load() -> Self {
        let preferences = EditorPreferences::load();
        Self {
            line_wrap: State::new(preferences.line_wrap),
            show_line_count: State::new(preferences.show_line_count),
            font_size: State::new(preferences.font_size),
            persisted: Rc::new(RefCell::new(preferences)),
            save_error: Rc::new(RefCell::new(None)),
        }
    }

    fn snapshot(&self) -> EditorPreferences {
        EditorPreferences {
            line_wrap: self.line_wrap.get(),
            show_line_count: self.show_line_count.get(),
            font_size: self.font_size.get(),
        }
    }

    fn persist_if_changed(&self) {
        let preferences = self.snapshot();
        if *self.persisted.borrow() == preferences {
            self.save_error.borrow_mut().take();
            return;
        }
        match preferences.save() {
            Ok(()) => {
                *self.persisted.borrow_mut() = preferences;
                self.save_error.borrow_mut().take();
            }
            Err(error) => {
                *self.save_error.borrow_mut() = Some(error.to_string());
            }
        }
    }
}

fn file_type_for_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "md" | "markdown" => "Markdown",
        "xml" => "XML",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" | "mts" | "cts" => "TypeScript",
        "rs" => "Rust",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hpp" => "C++",
        "py" => "Python",
        "sh" | "bash" | "zsh" => "Shell Script",
        _ => "Plain Text",
    }
}

struct Original {
    path: PathBuf,
    bytes: Vec<u8>,
}

struct TextContent {
    original: Option<Original>,
    endings: LineEndings,
    text: String,
    writes_bom: bool,
}
const DOCUMENT_LIMIT: usize = 64 * 1024 * 1024;
fn save_error(error: SaveError) -> String {
    let language = Language::current();
    match error {
        SaveError::TooLarge => language.text(
            "The file would exceed 64 MiB. Shorten the text before saving.",
            "保存すると64 MiBを超えます。文章を短くしてから保存してください。",
        ),
        SaveError::OutOfMemory => language.text(
            "Not enough memory to save. Close other applications and try again.",
            "保存に必要なメモリが不足しています。他のアプリを閉じて、もう一度お試しください。",
        ),
    }.to_owned()
}

#[derive(Clone, Default)]
struct TextFormat {
    baseline: std::sync::Arc<std::sync::Mutex<Option<Original>>>,
}

impl TextFormat {
    // Only the controller's apply callback knows that this read was accepted.
    // A cancelled or superseded read must not change the next save's baseline.
    fn accept(&self, mut content: TextContent) -> TextContent {
        *self.baseline.lock().unwrap() = content.original.take();
        content
    }
}

fn conflict_message() -> String {
    Language::current().text(
        "The document changed elsewhere. Use Save As to keep both versions.",
        "別の場所で変更されています。「名前を付けて保存」で両方の内容を残せます。",
    ).to_owned()
}
fn check_original(expected: &[u8], current: std::io::Result<Vec<u8>>) -> Result<(), String> {
    match current {
        Ok(bytes) if bytes == expected => Ok(()),
        Ok(_) => Err(conflict_message()),
        Err(_) => Err(Language::current().text(
            "Could not check the original file. Use Save As to keep your changes.",
            "元のファイルを確認できません。「名前を付けて保存」で変更を残してください。",
        ).to_owned()),
    }
}

fn save_io_error(error: std::io::Error) -> String {
    use std::io::ErrorKind;
    let language = Language::current();
    match error.kind() {
        ErrorKind::WouldBlock => language.text(
            "The file may have changed or be in use. Use Save As to keep your changes.",
            "ファイルが変更されたか、使用中です。「名前を付けて保存」で変更を残してください。",
        ),
        ErrorKind::NotFound => language.text(
            "The save destination is no longer available. Use Save As to keep your changes.",
            "保存先が見つかりません。「名前を付けて保存」で変更を保存してください。",
        ),
        ErrorKind::ReadOnlyFilesystem => language.text(
            "This drive is read-only. Closing without saving will lose your changes.",
            "読み取り専用のため保存できません。保存せずに閉じると変更が失われます。",
        ),
        ErrorKind::PermissionDenied => language.text(
            "You cannot write here. Use Save As to choose another location.",
            "この場所には書き込めません。「名前を付けて保存」で別の保存先を選んでください。",
        ),
        ErrorKind::StorageFull => language.text(
            "The drive is full. Free up space and try saving again.",
            "空き容量が足りません。空きを増やしてから、もう一度保存してください。",
        ),
        _ => return format!("{} ({error})", language.text(
            "Could not confirm the save. Keep the document open and save a copy elsewhere.",
            "保存を確認できません。書類を閉じずに、別の場所にコピーを保存してください。",
        )),
    }.to_owned()
}

fn read_error(language: Language, kind: std::io::ErrorKind) -> &'static str {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::FileTooLarge => language.text(
            "Choose a file no larger than 64 MiB.",
            "64 MiB 以下のファイルを選んでください。",
        ),
        ErrorKind::OutOfMemory => language.text(
            "Not enough memory to open this file. Close other applications and try again.",
            "メモリが不足しています。他のアプリを閉じてからもう一度開いてください。",
        ),
        ErrorKind::PermissionDenied => language.text(
            "You do not have permission to read this file.",
            "このファイルを読み取る権限がありません。",
        ),
        ErrorKind::NotFound => language.text(
            "The file could not be found. Check its location and try again.",
            "ファイルが見つかりません。保存場所を確認してください。",
        ),
        _ => language.text(
            "Could not read this file. Check the drive and try again.",
            "ファイルを読み込めません。ドライブの状態を確認してください。",
        ),
    }
}

impl DocumentFormat for TextFormat {
    type Content = TextContent;
    fn read(&self, file: &DocumentFile) -> Result<(TextContent, DocumentMetadata), String> {
        let language = Language::current();
        let original = file.read_limited(DOCUMENT_LIMIT)
            .map_err(|error| read_error(language, error.kind()))?;
        // Validate in place before allocating the editor copy. Keep the original
        // bytes (including any BOM) intact for the next conflict check.
        let decoded = std::str::from_utf8(&original).map_err(|_| language.text(
            "Edit opens UTF-8 text. Convert a copy of this file to UTF-8 and try again.",
            "Edit で開けるのは UTF-8 のテキストです。ファイルのコピーを UTF-8 に変換してください。",
        ))?;
        let body = decoded.strip_prefix('\u{feff}');
        let writes_bom = body.is_some();
        let body = body.unwrap_or(decoded);
        let mut text = String::new();
        text.try_reserve_exact(body.len())
            .map_err(|_| read_error(language, std::io::ErrorKind::OutOfMemory))?;
        text.push_str(body);
        let metadata = DocumentMetadata::new(
            file_type_for_path(file.path()),
            if writes_bom {
                "UTF-8 with BOM"
            } else {
                "UTF-8"
            },
        );
        let endings = LineEndings::detect(&text)
            .map_err(|_| read_error(language, std::io::ErrorKind::OutOfMemory))?;
        let original = Some(Original { path: file.path().to_owned(), bytes: original });
        Ok((TextContent { original, text, writes_bom, endings }, metadata))
    }
    fn write(&self, file: &DocumentFile, content: TextContent) -> Result<DocumentMetadata, String> {
        let bytes = content.endings
            .encode(content.text, content.writes_bom, DOCUMENT_LIMIT)
            .map_err(save_error)?;
        let mut previous = self.baseline.lock().unwrap();
        if let Some(Original { path, bytes: expected }) = previous.as_ref()
            && path == file.path()
        {
            check_original(expected, file.read_limited(DOCUMENT_LIMIT))?;
        }
        file.replace_contents(&bytes).map_err(save_io_error)?;
        *previous = Some(Original { path: file.path().to_owned(), bytes });
        Ok(DocumentMetadata::new(
            file_type_for_path(file.path()),
            if content.writes_bom {
                "UTF-8 with BOM"
            } else {
                "UTF-8"
            },
        ))
    }
}
fn make_document_controller(
    document: DocumentIdentity,
    editor: TextEditorInteractionState,
) -> DocumentController {
    let metadata = DocumentMetadata::new(document.file_type, document.encoding)
        .writable(document.can_save || document.path.is_none());
    let info = match document.path {
        Some(path) => DocumentInfo::at(path, metadata),
        None => DocumentInfo::untitled(metadata),
    };
    let writes_bom = Rc::new(Cell::new(document.writes_bom));
    let revision_editor = editor.clone();
    let fallback_editor = editor.clone();
    let snapshot_editor = editor.clone();
    let snapshot_bom = writes_bom.clone();
    let endings = Rc::new(RefCell::new(LineEndings::default()));
    let snapshot_endings = endings.clone();
    let format = TextFormat::default();
    DocumentController::new_background(
        info,
        None,
        move || revision_editor.revision(),
        DocumentIo::new(
            format.clone(),
            move || {
                let endings = snapshot_endings.borrow().clone();
                let writes_bom = snapshot_bom.get();
                let breaks = snapshot_editor.statistics().0 - 1;
                let text = snapshot_editor.with_value(|value| {
                    endings.snapshot(value, breaks, writes_bom, DOCUMENT_LIMIT)
                }).map_err(save_error)?;
                Ok(TextContent { original: None, text, writes_bom, endings })
            },
            move |content| {
                let content = format.accept(content);
                editor.set_value(content.text);
                writes_bom.set(content.writes_bom);
                endings.replace(content.endings);
            },
        ),
    )
    .unwrap_or_else(|error| {
        // Fail closed: never fall back to blocking I/O on the UI thread.
        DocumentController::new(
            DocumentInfo::untitled(DocumentMetadata::new("Plain Text", "UTF-8")),
            None,
            move || fallback_editor.revision(),
            {
                let error = error.to_string();
                move |_| Err(format!("Document workers are unavailable: {error}"))
            },
            move |_| Err(format!("Document workers are unavailable: {error}")),
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditFocus {
    Editor,
    Find,
}

#[derive(Default)]
struct FindState {
    visible: bool,
    last_query: String,
    result: Option<(usize, usize)>,
    revision: u64,
    selected_hit: std::ops::Range<usize>,
    total: usize,
    focus_after_layout: Option<EditFocus>,
    focus_bounds: Option<Rect>,
}
impl FindState {
    fn request_focus(&mut self, target: EditFocus) {
        self.focus_after_layout = Some(target);
        self.focus_bounds = None;
    }
}

struct EditView {
    recovery: Result<Rc<recovery::Recovery>, std::io::ErrorKind>,
    language: Language,
    editor_state: TextEditorInteractionState,
    editor: Rc<TextEditor>,
    find_field_state: TextFieldInteractionState,
    find_field: Rc<TextField>,
    find_state: Rc<RefCell<FindState>>,
    document: DocumentController,
    preferences: EditorPreferenceModel,
    settings_visible: State<bool>,
    settings: EditSettingsView,
    editor_bounds: Rc<Cell<Option<Rect>>>,
    footer_bounds: Rc<Cell<Option<Rect>>>,
}

// Observe the bounds assigned by ViewKit; never compute a second layout for
// focus requests or partial status redraws.
struct LayoutBounds<V> {
    content: V,
    bounds: Option<Rc<Cell<Option<Rect>>>>,
    focus: Option<EditFocus>,
    find_state: Rc<RefCell<FindState>>,
}
impl<V: View> View for LayoutBounds<V> {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.content.measure(constraints, context)
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        if let Some(record) = &self.bounds {
            record.set(Some(bounds));
        }
        if let Some(target) = self.focus {
            let mut state = self.find_state.borrow_mut();
            if state.focus_after_layout == Some(target) {
                state.focus_bounds = Some(bounds);
            }
        }
        self.content.paint(bounds, context);
    }
    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        // Event layout can run before ViewKit publishes any focus targets.
        self.content.handle_event(bounds, event, context)
    }
}

impl EditView {
    fn new(
        editor_state: TextEditorInteractionState,
        document: DocumentController,
        preferences: EditorPreferenceModel,
        settings_visible: State<bool>,
        language: Language,
    ) -> Self {
        let find_field_state = TextFieldInteractionState::new();
        let settings =
            EditSettingsView::new(preferences.clone(), settings_visible.clone(), language);
        Self {
            language,
            recovery: Err(std::io::ErrorKind::NotFound),
            editor: Rc::new(
                TextEditor::with_interaction(editor_state.clone())
                    .placeholder(language.text("Start typing", "ここに入力"))
                    .monospaced(true)
                    .line_wrap(preferences.line_wrap.get())
                    .font_size(preferences.font_size.get()),
            ),
            editor_state,
            find_field: Rc::new(
                TextField::with_interaction(find_field_state.clone())
                    .placeholder(language.text("Find", "検索"))
                    .size(TextFieldSize::Small),
            ),
            find_field_state,
            find_state: Rc::new(RefCell::new(FindState::default())),
            document,
            preferences,
            settings_visible,
            settings,
            editor_bounds: Rc::new(Cell::new(None)),
            footer_bounds: Rc::new(Cell::new(None)),
        }
    }

    fn save(&self) -> SaveRequest {
        self.document.request_save()
    }

    fn find_bar(&self, theme: &Theme) -> Toolbar<HStack> {
        Toolbar::new(
            HStack::new()
                .alignment(StackAlignment::Center)
                .gap(StackGap::Medium)
                .child(
                    LayoutBounds {
                        content: self.find_field.clone(),
                        bounds: None,
                        focus: Some(EditFocus::Find),
                        find_state: self.find_state.clone(),
                    }
                    .width(theme.layout.form_control_width),
                )
                .child(
                    Text::metadata(self.find_result_label())
                        .single_line(true)
                        .layout()
                        .flex_grow(1.0)
                        .flex_shrink(1.0),
                ),
        )
    }

    fn content(&self, theme: &Theme) -> Surface<VStack> {
        let mut layout = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None);
        if self.find_state.borrow().visible {
            layout = layout.child(self.find_bar(theme).layout().flex_shrink(0.0));
        }
        layout = layout.child(
            Surface::pane()
                .content(LayoutBounds {
                    content: self.editor.clone(),
                    bounds: Some(self.editor_bounds.clone()),
                    focus: Some(EditFocus::Editor),
                    find_state: self.find_state.clone(),
                })
                .layout()
                .flex_grow(1.0),
        );
        let footer = Surface::sidebar()
            .content(Padding::symmetric(theme.spacing.large, 0.0).content(self.status_bar()));
        layout = layout.child(
            LayoutBounds {
                content: footer,
                bounds: Some(self.footer_bounds.clone()),
                focus: None,
                find_state: self.find_state.clone(),
            }
            .height(theme.layout.status_bar_height)
            .flex_shrink(0.0),
        );
        Surface::app().content(layout)
    }

    fn redraw_status(&self, context: &mut EventContext<'_>) {
        if self.find_state.borrow().visible {
            context.request_redraw();
        } else if let Some(bounds) = self.footer_bounds.get() {
            context.request_redraw_in(bounds);
        } else {
            context.request_redraw();
        }
    }

    fn status_bar(&self) -> HStack {
        let document = self.document.info();
        let mut file_status = match document.metadata.file_type.as_str() {
            "Plain Text" => self.language.text("Plain Text", "プレーンテキスト"),
            "Shell Script" => self.language.text("Shell Script", "シェルスクリプト"),
            other => other,
        }
        .to_owned();
        let edited = self.document.is_edited();
        // Failed opens and saves already present their full error in a dialog.
        // Keep the unsaved state and recovery guidance visible underneath it.
        let document_status = if edited { None } else { self.document.status() };
        if let Some(status) = &document_status {
            file_status.push_str("    ");
            file_status.push_str(status);
        } else if edited {
            file_status.push_str("    ");
            file_status.push_str(self.language.text("Edited", "編集中"));
        }
        let warning = match &self.recovery {
            Err(std::io::ErrorKind::InvalidData) if !edited => self.language.text(
                "Could not read the previous draft", "前回の下書きを読み込めませんでした",
            ),
            Err(std::io::ErrorKind::AlreadyExists) if !edited => "",
            Err(_) if !edited => self.language.text(
                "Draft recovery unavailable", "下書きの自動復元を利用できません",
            ),
            Err(std::io::ErrorKind::AlreadyExists) => self.language.text(
                "Another draft is kept · Save manually", "別の下書きを保護中です。手動で保存してください",
            ),
            Err(_) => self.language.text(
                "Recovery unavailable · Save manually", "自動復元できません。手動で保存してください",
            ),
            Ok(session) if edited => session.status(self.language),
            _ => "",
        };
        if !warning.is_empty() {
            if self.recovery.is_err() && document_status.is_none() {
                file_status = warning.to_owned();
            } else {
                file_status.push_str("    ");
                file_status.push_str(warning);
            }
        }
        let (lines, characters) = self.editor_state.statistics();
        let character_count = match self.language {
            Language::English if characters == 1 => format!("{characters} character"),
            Language::English => format!("{characters} characters"),
            Language::Japanese => format!("{characters}文字"),
        };
        let encoding = document.metadata.encoding;
        let statistics = if self.preferences.show_line_count.get() {
            let line_count = match self.language {
                Language::English if lines == 1 => format!("{lines} line"),
                Language::English => format!("{lines} lines"),
                Language::Japanese => format!("{lines}行"),
            };
            format!("{encoding}    {line_count}    {character_count}")
        } else {
            format!("{encoding}    {character_count}")
        };
        HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Large)
            .child(
                Text::metadata(file_status)
                    .single_line(true)
                    .layout()
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
            )
            .child(
                Text::metadata(statistics)
                    .single_line(true)
                    .alignment(TextAlignment::End)
                    .layout()
                    .flex_shrink(1.0),
            )
    }

    fn update_find_result(&self, backwards: bool, from_start: bool) {
        let query = self.find_field_state.value();
        let result = self.editor_state.find_match(&query, backwards, from_start);
        let mut state = self.find_state.borrow_mut();
        state.last_query = query;
        state.result = result;
        state.total = result.map_or(0, |(_, total)| total);
        state.selected_hit = self.editor_state.selection();
        state.revision = self.editor_state.revision();
    }

    fn find_result_label(&self) -> String {
        let mut state = self.find_state.borrow_mut();
        let revision = self.editor_state.revision();
        if revision != state.revision {
            state.result = None;
            state.total = self.editor_state.match_count(&state.last_query);
            state.revision = revision;
        }
        if state.last_query.is_empty() {
            String::new()
        } else if let Some((current, total)) = state.result
            && self.editor_state.selection() == state.selected_hit
        {
            match self.language {
                Language::English => format!("{current} of {total}"),
                Language::Japanese => format!("{total}件中{current}件目"),
            }
        } else if state.total > 0 {
            match self.language {
                Language::English if state.total == 1 => "1 match".into(),
                Language::English => format!("{} matches", state.total),
                Language::Japanese => format!("{}件", state.total),
            }
        } else {
            self.language
                .text("No results", "一致する箇所がありません")
                .into()
        }
    }
}

impl View for EditView {
    fn measure(&self, constraints: Constraints, _context: &mut MeasureContext<'_>) -> Size {
        constraints.constrain(constraints.maximum)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        if let Ok(session) = &self.recovery {
            session.observe(&self.editor_state, self.document.is_edited());
        }
        if self.settings_visible.get() {
            self.settings.paint(bounds, context);
            if self.document.is_presenting() {
                self.document.paint(bounds, context);
            }
            return;
        }
        self.content(context.theme).paint(bounds, context);
        if self.document.is_presenting() {
            self.document.paint(bounds, context);
        }
    }

    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        if self.document.is_presenting() {
            return self.document.handle_event(bounds, event, context);
        }

        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('o' | 'O'),
                modifiers
            } if modifiers.shortcut()
        ) {
            self.document.open();
            context.request_redraw();
            return EventResult::Consumed;
        }
        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('w' | 'W'),
                modifiers
            } if modifiers.shortcut()
        ) {
            request_close_key_window();
            context.request_redraw();
            return EventResult::Consumed;
        }
        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('q' | 'Q'),
                modifiers
            } if modifiers.shortcut()
        ) {
            request_quit();
            context.request_redraw();
            return EventResult::Consumed;
        }

        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character(','),
                modifiers
            } if modifiers.shortcut()
        ) {
            self.settings_visible.set(!self.settings_visible.get());
            context.request_redraw();
            return EventResult::Consumed;
        }

        if self.settings_visible.get() {
            if matches!(
                event,
                ViewEvent::KeyPressed {
                    key: Key::Escape,
                    ..
                }
            ) {
                self.settings_visible.set(false);
                context.request_redraw();
                return EventResult::Consumed;
            }
            let result = self.settings.handle_event(bounds, event, context);
            self.preferences.persist_if_changed();
            return result;
        }

        if matches!(
            event,
            ViewEvent::PointerFocusRequested { .. } | ViewEvent::FocusChanged { focused: false }
        ) {
            let mut state = self.find_state.borrow_mut();
            state.focus_after_layout = None;
            state.focus_bounds = None;
        } else if !matches!(event, ViewEvent::KeyboardFocusRequested { .. }) {
            // Opening/closing Find changes the editor bounds. Wait until paint
            // has registered the new target in ViewKit's accessibility order;
            // requesting the old rectangle would lose focus on the next frame.
            let target = {
                let mut state = self.find_state.borrow_mut();
                let bounds = state.focus_bounds.take();
                if bounds.is_some() {
                    state.focus_after_layout = None;
                }
                bounds
            };
            if let Some(target) = target {
                self.content(context.theme()).handle_event(
                    bounds,
                    &ViewEvent::KeyboardFocusRequested {
                        bounds: Some(target),
                    },
                    context,
                );
                context.request_keyboard_focus(target);
            }
        }

        if matches!(event, ViewEvent::FocusChanged { focused: true })
            && !self.find_state.borrow().visible
        {
            if let Some(editor) = self.editor_bounds.get() {
                context.request_keyboard_focus(editor);
            } else {
                // Activation may precede the first accessibility tree.
                self.editor_state.focus();
                self.find_state.borrow_mut().request_focus(EditFocus::Editor);
                context.request_redraw();
            }
        }

        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('s' | 'S'),
                modifiers
            } if modifiers.shortcut() && modifiers.shift()
        ) {
            self.document.save_as();
            context.request_redraw();
            return EventResult::Consumed;
        }
        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('s' | 'S'),
                modifiers
            } if modifiers.shortcut()
        ) {
            let _ = self.save();
            self.redraw_status(context);
            return EventResult::Consumed;
        }
        if matches!(
            event,
            ViewEvent::KeyPressed {
                key: Key::Character('f' | 'F'),
                modifiers
            } if modifiers.shortcut()
        ) {
            {
                let mut state = self.find_state.borrow_mut();
                state.visible = true;
                state.request_focus(EditFocus::Find);
            }
            self.find_field_state.set_focused(true);
            let _ = self.editor.handle_event(
                self.editor_bounds.get().unwrap_or(bounds),
                &ViewEvent::KeyboardFocusRequested { bounds: None },
                context,
            );
            context.request_redraw();
            return EventResult::Consumed;
        }

        if self.find_state.borrow().visible
            && matches!(
                event,
                ViewEvent::KeyPressed {
                    key: Key::Escape,
                    ..
                }
            )
        {
            {
                let mut state = self.find_state.borrow_mut();
                state.visible = false;
                state.request_focus(EditFocus::Editor);
            }
            self.find_field_state.set_focused(false);
            self.editor_state.focus();
            context.request_redraw();
            return EventResult::Consumed;
        }

        if self.find_state.borrow().visible
            && self.find_field_state.is_focused()
            && let ViewEvent::KeyPressed {
                key: Key::Enter,
                modifiers,
            } = event
        {
            self.update_find_result(modifiers.shift(), false);
            context.request_redraw();
            return EventResult::Consumed;
        }

        let revision = self.editor_state.revision();
        let selected_hit = || {
            let state = self.find_state.borrow();
            state.visible && state.result.is_some() && state.selected_hit == self.editor_state.selection()
        };
        let was_selected = selected_hit();
        let result = self
            .content(context.theme())
            .handle_event(bounds, event, context);
        if self.find_state.borrow().visible {
            let query = self.find_field_state.value();
            if query != self.find_state.borrow().last_query {
                self.update_find_result(false, true);
                context.request_redraw();
            } else if was_selected != selected_hit() {
                context.request_redraw();
            }
        }
        if self.editor_state.revision() != revision {
            self.document.clear_status();
            self.redraw_status(context);
        }
        result
    }
}

struct EditSettingsView {
    language: Language,
    page: Rc<SettingsPage<FormSections>>,
    done: ButtonInteractionState,
    toolbar: ActionToolbarState<()>,
    visible: State<bool>,
    scroll: ScrollState,
    preferences: EditorPreferenceModel,
}

impl EditSettingsView {
    fn new(preferences: EditorPreferenceModel, visible: State<bool>, language: Language) -> Self {
        let font_size = preferences.font_size.get();
        let font_control = HStack::new()
            .gap(StackGap::Medium)
            .child(
                Slider::new(preferences.font_size.binding())
                    .range(ui_size::MIN_FONT..=ui_size::MAX_FONT)
                    .step(1.0)
                    .frame(Theme::current().layout.range_control_width, Theme::current().layout.control_height),
            )
            .child(
                Text::metadata(format!("{font_size:.0} pt"))
                    .frame(Theme::current().controls.touch_height, Theme::current().layout.control_height),
            );
        let page = SettingsPage::form(language.text("Editor", "エディタ"))
            .subtitle(language.text(
                "Choose how documents are displayed while editing.",
                "編集中の書類の表示方法を選びます。",
            ))
            .section(
                SettingsSection::new(language.text("Text Editing", "テキスト編集"))
                    .row(
                        SettingsRow::new(
                            language.text("Line Wrapping", "行の折り返し"),
                            Switch::new(preferences.line_wrap.binding()),
                        )
                        .compact()
                        .description(language.text(
                            "Wrap long lines to the width of the window",
                            "長い行をウィンドウの幅で折り返します",
                        )),
                    )
                    .row(
                        SettingsRow::new(language.text("Text Size", "文字サイズ"), font_control)
                            .compact()
                            .description(
                                language.text("Size of document text", "書類の本文の文字サイズ"),
                            ),
                    ),
            )
            .section(
                SettingsSection::new(language.text("Status Bar", "ステータスバー")).row(
                    SettingsRow::new(
                        language.text("Show Line Count", "行数を表示"),
                        Switch::new(preferences.show_line_count.binding()),
                    )
                    .compact()
                    .description(language.text(
                        "Show the number of lines in the document footer",
                        "ステータスバーに書類の行数を表示します",
                    )),
                ),
            );
        Self {
            language,
            page: Rc::new(page),
            done: ButtonInteractionState::new(),
            toolbar: ActionToolbarState::new(),
            visible,
            scroll: ScrollState::new(),
            preferences,
        }
    }

    fn content(&self) -> VStack {
        let visible = self.visible.clone();
        let actions = ActionToolbar::new(self.toolbar.clone())
            .title(self.language.text("Settings", "設定"))
            .trailing(
                (),
                Button::with_interaction_and_label(
                    self.done.clone(),
                    self.language.text("Done", "完了"),
                )
                .on_click(move || visible.set(false)),
            );
        let mut content = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None)
            .child(Toolbar::new(actions))
            .child(
                Surface::pane()
                    .content(
                        Scroll::new(self.scroll.clone())
                            .axis(ScrollAxis::Vertical)
                            .content(
                                Padding::all(Theme::current().spacing.extra_large)
                                    .content(self.page.clone()),
                            ),
                    )
                    .layout()
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
            );
        if let Some(error) = self.preferences.save_error.borrow().as_ref() {
            let message = match self.language {
                Language::English => format!("Unable to save settings: {error}"),
                Language::Japanese => format!("設定を保存できませんでした: {error}"),
            };
            content = content.child(
                Padding::symmetric(
                    Theme::current().spacing.large,
                    Theme::current().spacing.small,
                )
                .content(Text::metadata(message).color(Theme::current().colors.destructive))
                .layout()
                .flex_shrink(0.0),
            );
        }
        content
    }
}

impl View for EditSettingsView {
    fn measure(&self, constraints: Constraints, _context: &mut MeasureContext<'_>) -> Size {
        constraints.constrain(constraints.maximum)
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        Surface::app()
            .content(self.content())
            .paint(bounds, context);
    }
    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        Surface::app()
            .content(self.content())
            .handle_event(bounds, event, context)
    }
}

fn main() -> Result<(), ViewKitError> {
    match appcore::document::preview::serve(preview::generate) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "Preview failed: {error}");
            std::process::exit(1);
        }
    }
    run::<EditApp>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::viewkit::platform::KeyModifiers;
    use appcore::viewkit::typography::TextMeasurer;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn declared_document_icons_decode_and_rasterize() {
        for data in [
            include_bytes!("../resources/icons/text.svg").as_slice(),
            include_bytes!("../resources/icons/c.svg").as_slice(),
            include_bytes!("../resources/icons/cpp.svg").as_slice(),
            include_bytes!("../resources/icons/rust.svg").as_slice(),
            include_bytes!("../resources/icons/markdown.svg").as_slice(),
            include_bytes!("../resources/icons/json.svg").as_slice(),
        ] {
            let svg = appcore::viewkit::svg::SvgData::decode(data).unwrap();
            let image = appcore::viewkit::image::ImageData::from_svg(&svg, 72, 72).unwrap();
            assert_eq!(image.width(), 72);
        }
    }

    #[test]
    fn recognizes_structured_text_types() {
        assert_eq!(file_type_for_path(Path::new("settings.json")), "JSON");
        assert_eq!(file_type_for_path(Path::new("version.toml")), "TOML");
        assert_eq!(file_type_for_path(Path::new("notes.txt")), "Plain Text");
        assert_eq!(file_type_for_path(Path::new("README")), "Plain Text");
    }

    #[test]
    fn save_limit_counts_encoded_bytes_before_writing() {
        for text in ["a\nb", "a\r\nb", "a\rb", "あ\r\nb\nc"] {
            let endings = LineEndings::detect(text).unwrap();
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            for bom in [false, true] {
                let size = text.len() + if bom { 3 } else { 0 };
                let bytes = endings.encode(normalized.clone(), bom, size).unwrap();
                assert_eq!(bytes.len(), size);
                assert_eq!(endings.encode(normalized.clone(), bom, size - 1), Err(SaveError::TooLarge));
            }
        }
    }

    #[test]
    fn background_text_format_preserves_bom_and_rejects_invalid_utf8() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("edit-format-{}-{nonce}.txt", std::process::id()));
        fs::write(&path, b"\xef\xbb\xbfhello").unwrap();
        let file = DocumentFile::open(&path).unwrap();
        let (content, metadata) = TextFormat::default().read(&file).unwrap();
        assert_eq!(content.text, "hello");
        assert!(content.writes_bom);
        assert_eq!(metadata.encoding, "UTF-8 with BOM");
        file.replace_contents(&[0xff, 0xfe]).unwrap();
        let message = TextFormat::default().read(&file).err().unwrap();
        assert!(message.contains("UTF-8"));
        assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe]);
        fs::File::options().write(true).open(&path).unwrap()
            .set_len(DOCUMENT_LIMIT as u64 + 1).unwrap();
        let message = TextFormat::default().read(&file).err().unwrap();
        assert!(message.contains("64 MiB"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn opening_errors_identify_the_required_action() {
        use std::io::ErrorKind::*;
        for (kind, ja, en) in [
            (PermissionDenied, "権限", "permission"),
            (FileTooLarge, "64 MiB", "64 MiB"),
            (OutOfMemory, "メモリ", "memory"),
            (NotFound, "保存場所", "location"),
            (Other, "ドライブ", "drive"),
        ] {
            assert!(read_error(Language::Japanese, kind).contains(ja));
            assert!(read_error(Language::English, kind).contains(en));
        }
    }

    #[test]
    fn failed_original_read_is_not_an_external_edit() {
        use std::io::ErrorKind;
        assert!(check_original(b"original", Ok(b"original".to_vec())).is_ok());
        assert_eq!(check_original(b"original", Ok(b"changed".to_vec())), Err(conflict_message()));
        let read_error = check_original(b"original", Err(ErrorKind::PermissionDenied.into())).unwrap_err();
        assert_ne!(read_error, conflict_message());
        let denied = save_io_error(ErrorKind::ReadOnlyFilesystem.into());
        let full = save_io_error(ErrorKind::StorageFull.into());
        assert_ne!(denied, full);
        assert_ne!(denied, save_io_error(ErrorKind::PermissionDenied.into()));
        assert_ne!(denied, conflict_message());
        assert!(save_io_error(std::io::Error::other("sync failed")).contains("sync failed"));
    }

    #[test]
    fn external_in_place_edit_keeps_both_versions_available() {
        let path = std::env::temp_dir().join(format!("edit-conflict-{}", std::process::id()));
        fs::write(&path, "first").unwrap();
        let format = TextFormat::default();
        let file = DocumentFile::open(&path).unwrap();
        let mut draft = format.accept(format.read(&file).unwrap().0);
        draft.text = "local".into();
        fs::write(&path, "other").unwrap();
        assert!(format.write(&file, draft).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "other");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn discarded_open_does_not_disable_conflict_detection_for_the_visible_document() {
        let root = std::env::temp_dir().join(format!("edit-discarded-read-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        fs::write(&a, "first").unwrap();
        fs::write(&b, "second").unwrap();
        let file = DocumentFile::open(&a).unwrap();
        let format = TextFormat::default();
        let worker = format.clone();
        let mut draft = format.accept(worker.read(&file).unwrap().0);
        draft.text = "local".into();
        fs::write(&a, "external").unwrap();
        // Both opening another file and reloading the visible file may lose
        // the revision race. Neither result was applied by DocumentController.
        drop(worker.read(&DocumentFile::open(&b).unwrap()).unwrap());
        drop(worker.read(&file).unwrap());
        assert_eq!(worker.write(&file, draft).unwrap_err(), conflict_message());
        assert_eq!(fs::read(&a).unwrap(), b"external");
        let mut fresh = format.accept(worker.read(&file).unwrap().0);
        fresh.text.push_str(" accepted");
        worker.write(&file, fresh).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"external accepted");
        assert_eq!(fs::read(&b).unwrap(), b"second");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_preserves_utf8_bom_and_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("mochios-edit-save-{}-{unique}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("document.txt");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        TextFormat::default()
            .write(
                &DocumentFile::create(&path).unwrap(),
                TextContent {
                    original: None,
                    text: "new\ntext".into(),
                    writes_bom: true,
                    endings: LineEndings::default(),
                },
            )
            .unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"\xef\xbb\xbfnew\ntext");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn editor_round_trip_preserves_each_documents_line_endings() {
        let path = std::env::temp_dir().join(format!("edit-eol-{}.txt", std::process::id()));
        let editor = TextEditorInteractionState::new();
        for source in ["", "\n", "a\r\nb\r\n", "\u{feff}日本語\r\ntext", "a\rb\r", "\na\rb\r\nc"] {
            fs::write(&path, source).unwrap();
            let file = DocumentFile::open(&path).unwrap();
            let (mut content, _) = TextFormat::default().read(&file).unwrap();
            editor.set_value(content.text);
            content.text = editor.value();
            TextFormat::default().write(&file, content).unwrap();
            assert_eq!(fs::read(&path).unwrap(), source.as_bytes());
        }
        fs::remove_file(path).unwrap();
        let endings = LineEndings::detect("a\r\nb").unwrap();
        assert_eq!(endings.encode("a\nb\nc".into(), false, DOCUMENT_LIMIT).unwrap(), b"a\r\nb\r\nc");
    }

    #[test]
    fn save_shortcut_writes_the_current_editor_contents() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "mochios-edit-shortcut-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("document.txt");
        fs::write(&path, b"old").unwrap();

        let editor = TextEditorInteractionState::new();
        editor.set_value("saved from shortcut");
        editor.focus();
        let preferences = EditorPreferences::default();
        let preference_model = EditorPreferenceModel {
            line_wrap: State::new(preferences.line_wrap),
            show_line_count: State::new(preferences.show_line_count),
            font_size: State::new(preferences.font_size),
            persisted: Rc::new(RefCell::new(preferences)),
            save_error: Rc::new(RefCell::new(None)),
        };
        let document = make_document_controller(
            DocumentIdentity {
                file_type: "Plain Text",
                encoding: "UTF-8",
                contents: None,
                path: Some(path.clone()),
                writes_bom: false,
                can_save: true,
            },
            editor.clone(),
        );
        let view = EditView::new(
            editor,
            document,
            preference_model,
            State::new(false),
            Language::English,
        );
        let theme = Theme::LIGHT;
        let mut text_measurer = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text_measurer);

        let result = view.handle_event(
            Rect::new(0.0, 0.0, 800.0, 600.0),
            &ViewEvent::KeyPressed {
                key: Key::Character('s'),
                modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
            },
            &mut context,
        );

        assert_eq!(result, EventResult::Consumed);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fs::read_to_string(&path).unwrap_or_default() != "saved from shortcut" {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        fs::remove_dir_all(root).unwrap();
    }
    fn fixture_view() -> EditView {
        localized_fixture(Language::English)
    }

    fn localized_fixture(language: Language) -> EditView {
        editor_fixture(language, Some("alpha βeta alpha"))
    }

    fn editor_fixture(language: Language, initial: Option<&str>) -> EditView {
        let editor = TextEditorInteractionState::new();
        if let Some(value) = initial { editor.set_value(value); }
        editor.focus();
        let preferences = EditorPreferences::default();
        let model = EditorPreferenceModel {
            line_wrap: State::new(preferences.line_wrap),
            show_line_count: State::new(preferences.show_line_count),
            font_size: State::new(preferences.font_size),
            persisted: Rc::new(RefCell::new(preferences)),
            save_error: Rc::new(RefCell::new(None)),
        };
        let document = make_document_controller(
            DocumentIdentity {
                file_type: "Plain Text",
                encoding: "UTF-8",
                contents: None,
                path: None,
                writes_bom: false,
                can_save: false,
            },
            editor.clone(),
        );
        EditView::new(editor, document, model, State::new(false), language)
    }

    fn snapshot(
        view: &EditView,
        bounds: Rect,
        theme: &Theme,
    ) -> Vec<appcore::viewkit::accessibility::AccessibilityNode> {
        let mut list = appcore::viewkit::draw_command::DisplayList::new();
        let mut nodes = Vec::new();
        let mut text = TextMeasurer::new();
        view.paint(
            bounds,
            &mut PaintContext::new(&mut list, theme, &theme.typography, &mut text)
                .with_accessibility_nodes(&mut nodes),
        );
        nodes
    }

    #[test]
    fn an_unreadable_draft_is_visible_before_typing() {
        use appcore::viewkit::draw_command::{DisplayList, DrawCommand};
        use std::io::ErrorKind;
        for (language, error, message) in [
            (Language::English, ErrorKind::InvalidData, "Could not read the previous draft"),
            (Language::Japanese, ErrorKind::InvalidData, "前回の下書きを読み込めませんでした"),
            (Language::English, ErrorKind::PermissionDenied, "Draft recovery unavailable"),
            (Language::Japanese, ErrorKind::Other, "下書きの自動復元を利用できません"),
        ] {
            let mut view = editor_fixture(language, None);
            view.recovery = Err(error);
            assert!(!view.document.is_edited());
            for theme in [Theme::LIGHT, Theme::DARK] {
                let mut text = TextMeasurer::new();
                let mut list = DisplayList::new();
                view.paint(Rect::new(0.0, 0.0, 420.0, 600.0),
                    &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text));
                assert!(list.commands().iter().any(|draw| matches!(draw,
                    DrawCommand::DrawText { command } if command.text == message)));
            }
        }
    }

    #[test]
    fn visible_editor_chrome_follows_the_interface_language() {
        use appcore::viewkit::draw_command::{DisplayList, DrawCommand};

        for (language, file, display, find, no_results, settings, untitled) in [
            (
                Language::English,
                "File",
                "View",
                "Find",
                "No results",
                "Text Editing",
                "Untitled — Edit",
            ),
            (
                Language::Japanese,
                "ファイル",
                "表示",
                "検索",
                "一致する箇所がありません",
                "テキスト編集",
                "名称未設定 — Edit",
            ),
        ] {
            let view = localized_fixture(language);
            let mut app = EditApp {
                recovery: Err(std::io::ErrorKind::NotFound),
                editor: view.editor_state.clone(),
                document: view.document.clone(),
                preferences: view.preferences.clone(),
                settings_visible: view.settings_visible.clone(),
                launch_name: None,
                language,
            };
            assert_eq!(app.window().title(), untitled);
            app.launch_name = Some("Untitled.txt".to_owned());
            // A failed launch must not leave the original name on an empty buffer.
            assert_eq!(app.window().title(), untitled);
            view.find_state.borrow_mut().visible = true;
            view.find_state.borrow_mut().last_query = "absent".to_owned();
            assert_eq!(view.find_result_label(), no_results);
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                let bounds = Rect::new(0.0, 0.0, 420.0, 600.0);
                let caption = snapshot(&view, bounds, &theme);
                let search = caption
                    .iter()
                    .find(|node| {
                        node.role == AccessibilityRole::TextField
                            && node.label.as_deref() == Some(find)
                    })
                    .unwrap();
                assert!(
                    search.bounds.size.width > 0.0
                        && search.bounds.origin.x + search.bounds.size.width <= bounds.size.width
                );
                let mut text = TextMeasurer::new();
                let mut list = DisplayList::new();
                let bar = app.editor_window();
                bar.paint(
                    bounds,
                    &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text),
                );
                for label in [file, display] {
                    assert!(list.commands().iter().any(|draw| matches!(draw, DrawCommand::DrawText { command } if command.text == label)));
                }
                let mut list = DisplayList::new();
                view.settings.paint(
                    bounds,
                    &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text),
                );
                assert!(list.commands().iter().any(|draw| matches!(draw, DrawCommand::DrawText { command } if command.text == settings)));
            }
        }
    }

    #[test]
    fn editing_with_search_open_recounts_without_selecting_text() {
        let view = localized_fixture(Language::Japanese);
        view.find_state.borrow_mut().last_query = "春".into();
        view.editor_state.set_value("春夏春");
        view.editor_state.set_selection(3..6);
        assert_eq!(view.find_result_label(), "2件");
        assert_eq!(view.editor_state.selection(), 3..6);
        view.editor_state.set_value("冬");
        assert_eq!(view.find_result_label(), "一致する箇所がありません");
    }

    #[test]
    fn native_find_bar_preserves_search_navigation_and_document_contents() {
        let view = fixture_view();
        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        let theme = Theme::LIGHT;
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        view.handle_event(
            bounds,
            &ViewEvent::KeyPressed {
                key: Key::Character('f'),
                modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
            },
            &mut context,
        );
        assert!(view.find_state.borrow().visible);
        assert!(view.find_field_state.is_focused());
        view.handle_event(
            bounds,
            &ViewEvent::TextInput {
                text: "alpha".into(),
            },
            &mut context,
        );
        assert_eq!(view.find_state.borrow().result, Some((1, 2)));
        view.handle_event(
            bounds,
            &ViewEvent::KeyPressed {
                key: Key::Enter,
                modifiers: KeyModifiers::default(),
            },
            &mut context,
        );
        assert_eq!(view.find_state.borrow().result, Some((2, 2)));
        let label = view.find_result_label();
        let selected = view.editor_state.selection();
        view.editor_state.set_selection(0..0);
        assert_ne!(view.find_result_label(), label);
        view.editor_state.set_selection(selected);
        assert_eq!(view.find_result_label(), label);
        view.handle_event(
            bounds,
            &ViewEvent::KeyPressed {
                key: Key::Escape,
                modifiers: KeyModifiers::default(),
            },
            &mut context,
        );
        assert!(!view.find_state.borrow().visible);
        assert_eq!(view.editor_state.value(), "alpha βeta alpha");
    }

    #[test]
    fn native_find_geometry_matches_focus_and_footer_labels_do_not_overlap() {
        let view = fixture_view();
        view.find_state.borrow_mut().visible = true;
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [240.0, 360.0, 800.0] {
                let bounds = Rect::new(0.0, 0.0, width, 600.0);
                let nodes = snapshot(&view, bounds, &theme);
                let field = nodes
                    .iter()
                    .find(|n| {
                        n.label.as_deref() == Some("Find") && n.role == AccessibilityRole::TextField
                    })
                    .unwrap();
                let toolbar = nodes
                    .iter()
                    .find(|n| n.role == AccessibilityRole::Toolbar)
                    .unwrap()
                    .bounds;
                assert!(field.bounds.origin.x >= toolbar.origin.x);
                assert!(
                    field.bounds.origin.x + field.bounds.size.width
                        <= toolbar.origin.x + toolbar.size.width
                );
                assert!(
                    (field.bounds.origin.y + field.bounds.size.height * 0.5
                        - toolbar.origin.y
                        - toolbar.size.height * 0.5)
                        .abs()
                        < 0.1
                );
                let footer = view.footer_bounds.get().unwrap();
                let labels: Vec<_> = nodes
                    .iter()
                    .filter(|n| {
                        n.role == AccessibilityRole::StaticText
                            && n.bounds.origin.y >= footer.origin.y
                    })
                    .collect();
                assert_eq!(labels.len(), 2);
                assert!(labels[0].bounds.intersection(labels[1].bounds).is_none());
                for label in labels {
                    assert!(label.bounds.origin.x >= 0.0);
                    assert!(label.bounds.origin.x + label.bounds.size.width <= width + 0.01);
                }
            }
        }
    }

    #[test]
    fn standard_stack_keeps_editor_and_chrome_separate_during_resize() {
        let view = fixture_view();
        for theme in [Theme::LIGHT, Theme::DARK] {
            for visible in [false, true] {
                view.find_state.borrow_mut().visible = visible;
                for width in [240., 360., 800.] {
                    for height in [140., 320., 600.] {
                        let bounds = Rect::new(13., 17., width, height);
                        let nodes = snapshot(&view, bounds, &theme);
                        let editor = view.editor_bounds.get().unwrap();
                        let footer = view.footer_bounds.get().unwrap();
                        assert!(editor.size.width > 0. && editor.size.height > 0.);
                        assert!(editor.origin.y >= bounds.origin.y);
                        assert!(editor.origin.y + editor.size.height <= footer.origin.y + 0.1);
                        assert!(
                            (footer.origin.y + footer.size.height - bounds.origin.y - height).abs()
                                < 0.1
                        );
                        let text = nodes
                            .iter()
                            .find(|n| n.label.as_deref() == Some("Start typing"))
                            .unwrap();
                        assert_eq!(text.bounds, editor);
                        if visible {
                            let field = nodes
                                .iter()
                                .find(|n| n.label.as_deref() == Some("Find"))
                                .unwrap();
                            assert!(
                                field.bounds.origin.y + field.bounds.size.height
                                    <= editor.origin.y + 0.1
                            );
                        } else {
                            assert!(!nodes.iter().any(|n| n.label.as_deref() == Some("Find")));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn first_keystroke_after_window_activation_before_layout_reaches_the_document() {
        use appcore::viewkit::{event::EventDispatcher, platform::PlatformEvent};
        let view = fixture_view();
        let theme = Theme::LIGHT;
        let bounds = Rect::new(0., 0., 360., 320.);
        let mut dispatcher = EventDispatcher::new();
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        dispatcher.dispatch(&view, bounds, &PlatformEvent::Focused(false), &mut context);
        assert!(!view.editor_state.is_focused());
        dispatcher.dispatch(&view, bounds, &PlatformEvent::Focused(true), &mut context);
        dispatcher.set_accessibility_nodes(&snapshot(&view, bounds, &theme));
        let before = view.editor_state.value();
        dispatcher.dispatch(
            &view, bounds, &PlatformEvent::TextInput { text: "x".into() }, &mut context,
        );
        assert_eq!(view.editor_state.value(), format!("{before}x"));
    }

    #[test]
    fn find_and_escape_restore_focus_after_repaint_through_the_real_dispatcher() {
        use appcore::viewkit::{event::EventDispatcher, platform::PlatformEvent};
        let view = fixture_view();
        let theme = Theme::LIGHT;
        let bounds = Rect::new(0., 0., 360., 320.);
        let mut dispatcher = EventDispatcher::new();
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        dispatcher.set_accessibility_nodes(&snapshot(&view, bounds, &theme));
        dispatcher.dispatch(&view, bounds, &PlatformEvent::Focused(true), &mut context);
        dispatcher.dispatch(
            &view,
            bounds,
            &PlatformEvent::KeyPressed {
                key: Key::Character('f'),
                modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
            },
            &mut context,
        );
        dispatcher.set_accessibility_nodes(&snapshot(&view, bounds, &theme));
        dispatcher.dispatch(
            &view,
            bounds,
            &PlatformEvent::TextInput {
                text: "alpha".into(),
            },
            &mut context,
        );
        assert_eq!(view.find_field_state.value(), "alpha");
        assert_eq!(view.editor_state.value(), "alpha βeta alpha");
        assert!(view.find_field_state.is_focused());
        assert!(!view.editor_state.is_focused());
        dispatcher.dispatch(
            &view,
            bounds,
            &PlatformEvent::KeyPressed {
                key: Key::Escape,
                modifiers: KeyModifiers::default(),
            },
            &mut context,
        );
        dispatcher.set_accessibility_nodes(&snapshot(&view, bounds, &theme));
        dispatcher.dispatch(
            &view,
            bounds,
            &PlatformEvent::TextInput {
                text: "replacement".into(),
            },
            &mut context,
        );
        assert!(view.editor_state.value().contains("replacement"));
        assert_eq!(view.find_field_state.value(), "alpha");
        assert!(view.editor_state.is_focused());
        assert!(!view.find_field_state.is_focused());
    }

    #[test]
    fn short_settings_window_keeps_done_reachable_and_preserves_document() {
        use appcore::viewkit::platform::PointerButton;
        let view = fixture_view();
        view.settings_visible.set(true);
        let bounds = Rect::new(0.0, 0.0, 360.0, 320.0);
        let theme = Theme::LIGHT;
        let nodes = snapshot(&view, bounds, &theme);
        let done = nodes
            .iter()
            .find(|n| n.label.as_deref() == Some("Done") && n.role == AccessibilityRole::Button)
            .unwrap()
            .bounds;
        assert!(done.origin.y + done.size.height <= theme.layout.top_bar_height);
        let position = Point::new(
            done.origin.x + done.size.width * 0.5,
            done.origin.y + done.size.height * 0.5,
        );
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        for event in [
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            },
            ViewEvent::PointerReleased {
                position,
                button: PointerButton::Primary,
            },
        ] {
            view.handle_event(bounds, &event, &mut context);
        }
        assert!(!view.settings_visible.get());
        assert_eq!(view.editor_state.value(), "alpha βeta alpha");
    }
}
