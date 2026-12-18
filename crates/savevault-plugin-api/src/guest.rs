//! The plugin side of the WebAssembly ABI. A plugin implements [`Plugin`] and names its type in
//! [`export_plugin!`]; everything else here turns that into the exports SaveVault calls.

use crate::{
    ButtonTone, Event, FieldWidth, Gap, Interaction, Node, RenderInput, Reply, Request,
    Shape, TextSize, Tone,
};

/// What a plugin implements. `Default` builds it once, when SaveVault loads the module.
pub trait Plugin: Default {
    /// Draws the tab. Called every frame while the tab is open.
    fn render(&mut self, ui: &mut Ui, input: &RenderInput);

    /// Something happened in SaveVault.
    fn event(&mut self, _event: &Event) {}
}

/// Builds the tab's [`Node`] tree. Widgets that the player can change return what happened on
/// the last frame, so a plugin reads like ordinary immediate-mode code.
#[derive(Debug, Default)]
pub struct Ui {
    nodes: Vec<Node>,
    interactions: Vec<Interaction>,
}

impl Ui {
    pub fn new(interactions: Vec<Interaction>) -> Self {
        Self {
            nodes: Vec::new(),
            interactions,
        }
    }

    /// The finished tree.
    pub fn finish(self) -> Node {
        Node::Column {
            children: self.nodes,
        }
    }

    fn take(&mut self, key: &str) -> Option<Interaction> {
        let at = self.interactions.iter().position(|i| i.key() == key)?;
        Some(self.interactions.remove(at))
    }

    fn nested(&mut self, add: impl FnOnce(&mut Ui)) -> Vec<Node> {
        let mut inner = Ui {
            nodes: Vec::new(),
            interactions: std::mem::take(&mut self.interactions),
        };
        add(&mut inner);
        self.interactions = inner.interactions;
        inner.nodes
    }

    pub fn heading(&mut self, text: impl Into<String>) {
        self.nodes.push(Node::Heading { text: text.into() });
    }

    pub fn text(&mut self, text: impl Into<String>) {
        self.styled_text(text, Tone::Normal, TextSize::Body);
    }

    pub fn muted(&mut self, text: impl Into<String>) {
        self.styled_text(text, Tone::Muted, TextSize::Caption);
    }

    pub fn styled_text(&mut self, text: impl Into<String>, tone: Tone, size: TextSize) {
        self.nodes.push(Node::Text {
            text: text.into(),
            tone,
            size,
        });
    }

    pub fn mono(&mut self, text: impl Into<String>) {
        self.nodes.push(Node::Mono { text: text.into() });
    }

    pub fn badge(&mut self, text: impl Into<String>, tone: Tone) {
        self.nodes.push(Node::Badge {
            text: text.into(),
            tone,
        });
    }

    /// Whether it was clicked on the last frame.
    pub fn button(
        &mut self,
        key: &str,
        text: impl Into<String>,
        tone: ButtonTone,
    ) -> bool {
        self.nodes.push(Node::Button {
            key: key.to_string(),
            text: text.into(),
            tone,
            enabled: true,
        });
        matches!(self.take(key), Some(Interaction::Clicked { .. }))
    }

    /// A button that cannot be clicked.
    pub fn disabled_button(
        &mut self,
        key: &str,
        text: impl Into<String>,
        tone: ButtonTone,
    ) {
        self.nodes.push(Node::Button {
            key: key.to_string(),
            text: text.into(),
            tone,
            enabled: false,
        });
    }

    /// Updates `value` and says whether it changed.
    pub fn checkbox(
        &mut self,
        key: &str,
        text: impl Into<String>,
        value: &mut bool,
    ) -> bool {
        let changed = match self.take(key) {
            Some(Interaction::Toggled { value: new, .. }) if new != *value => {
                *value = new;
                true
            }
            _ => false,
        };
        self.nodes.push(Node::Checkbox {
            key: key.to_string(),
            text: text.into(),
            value: *value,
        });
        changed
    }

    pub fn slider(
        &mut self,
        key: &str,
        value: &mut f64,
        range: std::ops::RangeInclusive<f64>,
    ) -> bool {
        let changed = match self.take(key) {
            Some(Interaction::Value { value: new, .. }) if new != *value => {
                *value = new.clamp(*range.start(), *range.end());
                true
            }
            _ => false,
        };
        self.nodes.push(Node::Slider {
            key: key.to_string(),
            value: *value,
            min: *range.start(),
            max: *range.end(),
            suffix: None,
        });
        changed
    }

    pub fn text_field(
        &mut self,
        key: &str,
        value: &mut String,
        hint: &str,
        width: FieldWidth,
    ) -> bool {
        self.field(key, value, hint, width, false)
    }

    pub fn text_area(&mut self, key: &str, value: &mut String, hint: &str) -> bool {
        self.field(key, value, hint, FieldWidth::Fill, true)
    }

    fn field(
        &mut self,
        key: &str,
        value: &mut String,
        hint: &str,
        width: FieldWidth,
        multiline: bool,
    ) -> bool {
        let changed = match self.take(key) {
            Some(Interaction::Text { value: new, .. }) if new != *value => {
                *value = new;
                true
            }
            _ => false,
        };
        self.nodes.push(Node::TextField {
            key: key.to_string(),
            value: value.clone(),
            hint: hint.to_string(),
            width,
            multiline,
        });
        changed
    }

    /// Pills; updates `selected` and says whether it changed.
    pub fn choice(
        &mut self,
        key: &str,
        options: &[String],
        selected: &mut usize,
    ) -> bool {
        let changed = match self.take(key) {
            Some(Interaction::Chose { index, .. }) if index != *selected => {
                *selected = index.min(options.len().saturating_sub(1));
                true
            }
            _ => false,
        };
        self.nodes.push(Node::Choice {
            key: key.to_string(),
            options: options.to_vec(),
            selected: *selected,
        });
        changed
    }

    pub fn gap(&mut self, size: Gap) {
        self.nodes.push(Node::Gap { size });
    }

    pub fn separator(&mut self) {
        self.nodes.push(Node::Separator);
    }

    pub fn spinner(&mut self) {
        self.nodes.push(Node::Spinner);
    }

    pub fn card(&mut self, add: impl FnOnce(&mut Ui)) {
        let children = self.nested(add);
        self.nodes.push(Node::Card { children });
    }

    pub fn subcard(&mut self, add: impl FnOnce(&mut Ui)) {
        let children = self.nested(add);
        self.nodes.push(Node::Subcard { children });
    }

    pub fn notice(&mut self, tone: Tone, add: impl FnOnce(&mut Ui)) {
        let children = self.nested(add);
        self.nodes.push(Node::Notice { tone, children });
    }

    pub fn row(&mut self, add: impl FnOnce(&mut Ui)) {
        let children = self.nested(add);
        self.nodes.push(Node::Row { children });
    }

    /// One closure per column.
    pub fn columns(&mut self, columns: Vec<Column<'_>>) {
        let columns = columns.into_iter().map(|add| self.nested(add)).collect();
        self.nodes.push(Node::Columns { columns });
    }

    /// Free drawing. Returns where the pointer was over it on the last frame.
    pub fn canvas(
        &mut self,
        key: &str,
        height: f32,
        shapes: Vec<Shape>,
    ) -> Option<Pointer> {
        self.nodes.push(Node::Canvas {
            key: key.to_string(),
            height,
            shapes,
        });
        match self.take(key) {
            Some(Interaction::Pointer { x, y, pressed, .. }) => {
                Some(Pointer { x, y, pressed })
            }
            _ => None,
        }
    }
}

/// What draws one of [`Ui::columns`].
pub type Column<'a> = Box<dyn FnOnce(&mut Ui) + 'a>;

/// The pointer over a canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub pressed: bool,
}

/// Asks SaveVault for something. Outside SaveVault (a plugin's own tests) the answer comes from
/// [`testing::answer_with`].
pub fn call(request: &Request) -> Reply {
    let Ok(json) = serde_json::to_vec(request) else {
        return Reply::Error("the request could not be written".to_string());
    };
    let answer = host::call(&json);
    serde_json::from_slice(&answer).unwrap_or_else(|_| {
        Reply::Error("SaveVault's answer could not be read".to_string())
    })
}

// The ABI is raw memory shared with SaveVault: the one place a plugin needs `unsafe`.
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
mod host {
    #[link(wasm_import_module = "savevault")]
    unsafe extern "C" {
        fn sv_call(ptr: i32, len: i32) -> i64;
    }

    pub fn call(request: &[u8]) -> Vec<u8> {
        // SAFETY: SaveVault reads `len` bytes at `ptr` from this module's memory and answers with
        // a buffer it allocated through `sv_alloc`, which is handed back to the allocator here.
        let packed = unsafe { sv_call(request.as_ptr() as i32, request.len() as i32) };
        let (ptr, len) = crate::unpack(packed);
        // SAFETY: see above; `ptr` and `len` describe the buffer from `sv_alloc`.
        unsafe { super::abi::take(ptr, len) }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod host {
    pub fn call(request: &[u8]) -> Vec<u8> {
        super::testing::answer(request)
    }
}

/// A stand-in for SaveVault in a plugin's own (native) tests.
pub mod testing {
    use crate::{Reply, Request};
    use std::cell::RefCell;

    type Answer = Box<dyn Fn(&Request) -> Reply>;

    thread_local! {
        static ANSWER: RefCell<Option<Answer>> = const { RefCell::new(None) };
    }

    /// Answers this thread's [`super::call`]s with `answer`.
    pub fn answer_with(answer: impl Fn(&Request) -> Reply + 'static) {
        ANSWER.with(|a| *a.borrow_mut() = Some(Box::new(answer)));
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn answer(request: &[u8]) -> Vec<u8> {
        let reply = match serde_json::from_slice::<Request>(request) {
            Ok(request) => ANSWER.with(|a| match a.borrow().as_ref() {
                Some(answer) => answer(&request),
                None => Reply::Error("not running inside SaveVault".to_string()),
            }),
            Err(err) => Reply::Error(err.to_string()),
        };
        serde_json::to_vec(&reply).unwrap_or_default()
    }
}

/// Memory shared with SaveVault, used by [`export_plugin!`]. Pointers are 32-bit: this only
/// exists in a WebAssembly build.
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
#[doc(hidden)]
pub mod abi {
    use std::alloc::{Layout, alloc, dealloc};

    pub fn allocate(len: u32) -> u32 {
        if len == 0 {
            return 0;
        }
        let Ok(layout) = Layout::array::<u8>(len as usize) else {
            return 0;
        };
        // SAFETY: `layout` has a non-zero size.
        unsafe { alloc(layout) as usize as u32 }
    }

    /// # Safety
    /// `ptr` and `len` must come from [`allocate`] or [`give`], and be freed once.
    pub unsafe fn free(ptr: u32, len: u32) {
        if ptr == 0 || len == 0 {
            return;
        }
        if let Ok(layout) = Layout::array::<u8>(len as usize) {
            // SAFETY: the caller promises the buffer came from `allocate` with this length.
            unsafe { dealloc(ptr as usize as *mut u8, layout) };
        }
    }

    /// Copies the buffer at `ptr` out and frees it.
    ///
    /// # Safety
    /// As for [`free`].
    pub unsafe fn take(ptr: u32, len: u32) -> Vec<u8> {
        if ptr == 0 || len == 0 {
            return Vec::new();
        }
        // SAFETY: the caller promises `len` initialised bytes at `ptr`.
        let bytes = unsafe {
            std::slice::from_raw_parts(ptr as usize as *const u8, len as usize)
        }
        .to_vec();
        // SAFETY: as above.
        unsafe { free(ptr, len) };
        bytes
    }

    /// Hands `bytes` to SaveVault, which frees them with `sv_free`.
    pub fn give(bytes: &[u8]) -> i64 {
        let ptr = allocate(bytes.len() as u32);
        if ptr != 0 {
            // SAFETY: `allocate` returned room for exactly `bytes.len()` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    ptr as usize as *mut u8,
                    bytes.len(),
                )
            };
        }
        crate::pack(ptr, bytes.len() as u32)
    }

    /// The input SaveVault wrote at `ptr`.
    ///
    /// # Safety
    /// As for [`take`].
    pub unsafe fn input(ptr: i32, len: i32) -> Vec<u8> {
        // SAFETY: passed on from the caller.
        unsafe { take(ptr as u32, len as u32) }
    }
}

/// The one render step, outside the ABI: what `sv_render` does with the input bytes.
pub fn render_json<P: Plugin>(plugin: &mut P, input: &[u8]) -> Vec<u8> {
    let input: RenderInput = serde_json::from_slice(input).unwrap_or_default();
    let mut ui = Ui::new(input.interactions.clone());
    plugin.render(&mut ui, &input);
    serde_json::to_vec(&ui.finish()).unwrap_or_default()
}

/// What `sv_event` does with the input bytes.
pub fn event_json<P: Plugin>(plugin: &mut P, input: &[u8]) {
    if let Ok(event) = serde_json::from_slice::<Event>(input) {
        plugin.event(&event);
    }
}

/// Defines the module's exports (`sv_api`, `sv_alloc`, `sv_free`, `sv_render`, `sv_event`) for
/// the plugin type `$plugin`. In a native build (a plugin's own tests) it defines nothing.
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[cfg(target_arch = "wasm32")]
        #[allow(unsafe_code)]
        const _: () = {
            thread_local! {
                static SV_PLUGIN: ::std::cell::RefCell<Option<$plugin>> =
                    const { ::std::cell::RefCell::new(None) };
            }

            fn sv_with_plugin<R>(f: impl FnOnce(&mut $plugin) -> R) -> R {
                SV_PLUGIN.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    f(slot.get_or_insert_with(
                        <$plugin as ::core::default::Default>::default,
                    ))
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn sv_api() -> i32 {
                $crate::API_VERSION as i32
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn sv_alloc(len: i32) -> i32 {
                $crate::guest::abi::allocate(len as u32) as i32
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn sv_free(ptr: i32, len: i32) {
                // SAFETY: SaveVault frees each buffer it was given once, with its length.
                unsafe { $crate::guest::abi::free(ptr as u32, len as u32) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn sv_render(ptr: i32, len: i32) -> i64 {
                // SAFETY: SaveVault wrote `len` bytes at `ptr`, in a buffer from `sv_alloc`.
                let input = unsafe { $crate::guest::abi::input(ptr, len) };
                let tree = sv_with_plugin(|p| $crate::guest::render_json(p, &input));
                $crate::guest::abi::give(&tree)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn sv_event(ptr: i32, len: i32) {
                // SAFETY: as for `sv_render`.
                let input = unsafe { $crate::guest::abi::input(ptr, len) };
                sv_with_plugin(|p| $crate::guest::event_json(p, &input));
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Counter {
        clicks: u32,
        on: bool,
    }

    impl Plugin for Counter {
        fn render(&mut self, ui: &mut Ui, _input: &RenderInput) {
            ui.card(|ui| {
                if ui.button("add", "Add", ButtonTone::Primary) {
                    self.clicks += 1;
                }
                ui.checkbox("on", "On", &mut self.on);
            });
            ui.text(format!("{}", self.clicks));
        }
    }

    #[test]
    fn a_click_on_the_last_frame_reaches_the_widget_inside_a_card() {
        let mut plugin = Counter::default();
        let input = RenderInput {
            width: 400.0,
            dark: false,
            interactions: vec![
                Interaction::Clicked { key: "add".into() },
                Interaction::Toggled {
                    key: "on".into(),
                    value: true,
                },
            ],
        };
        let tree: Node = serde_json::from_slice(&render_json(
            &mut plugin,
            &serde_json::to_vec(&input).unwrap(),
        ))
        .unwrap();

        assert_eq!(plugin.clicks, 1);
        assert!(plugin.on);
        let Node::Column { children } = tree else {
            panic!("root is a column")
        };
        assert!(matches!(&children[0], Node::Card { children } if children.len() == 2));
    }

    #[test]
    fn calls_outside_savevault_are_answered_by_the_test_stand_in() {
        assert!(matches!(call(&Request::GamesList), Reply::Error(_)));
        testing::answer_with(|request| match request {
            Request::GamesList => Reply::Ok(serde_json::json!([])),
            _ => Reply::Error("no".into()),
        });
        assert_eq!(call(&Request::GamesList), Reply::Ok(serde_json::json!([])));
    }
}
