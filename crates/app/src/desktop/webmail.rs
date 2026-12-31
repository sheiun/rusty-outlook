//! Shows prepared pages in system web views laid over the reading pane.
//!
//! A page runs no scripts and keeps no data. Its policy permits embedded
//! pictures only, and every navigation away from it is refused here. Reports
//! arrive on a channel because views call back outside a GPUI update.
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSResponder, NSView};
use objc2_foundation::{NSError, NSNumber, NSPoint, NSRect, NSSize, NSString};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ptr::NonNull,
    sync::Arc,
};

/// Fit wide tables like a mail client: shrink to half, then scroll sideways.
const MEASURE: &str = "(() => {
    const mail = document.getElementById('rusty-mail');
    if (!mail) return 0;
    mail.style.zoom = 1;
    const room = document.documentElement.clientWidth, wide = mail.scrollWidth;
    if (room && wide > room + 1) mail.style.zoom = Math.max(.5, room / wide);
    return Math.ceil(mail.getBoundingClientRect().height);
})()";
/// The picture at a point of the page. A linked picture stays a link, and
/// spacers are not worth opening.
const PICTURE: &str = "(() => {
    const hit = document.elementFromPoint(X, Y);
    if (!hit || hit.tagName !== 'IMG' || hit.closest('a[href]')) return '';
    return Math.min(hit.naturalWidth, hit.naturalHeight) < 16 ? '' : hit.src;
})()";
const MAX_HEIGHT: f64 = 60_000.;

#[derive(Debug, PartialEq)]
pub enum Event {
    Height(String, f32),
    Link(String),
    Lost(String),
    /// The address of a clicked picture, usually with its content.
    Picture(String),
    /// A command from [`Placement::menu`], by its label.
    Command(String, String),
}

/// Left, top, width and height from the top left of the window.
pub type Area = [f32; 4];

#[derive(Clone)]
pub struct Placement {
    pub key: String,
    pub html: Arc<str>,
    pub area: Area,
    /// Not measured yet. The page loads without being seen.
    pub hidden: bool,
    /// Commands added to the page's own menu. An empty label separates.
    pub menu: Vec<(String, bool)>,
}

struct MailIvars {
    key: String,
    events: async_channel::Sender<Event>,
    commands: RefCell<Vec<(String, bool)>>,
    under: Retained<NSView>,
    pressed: Cell<Option<NSPoint>>,
}

define_class!(
    // SAFETY: WKWebView has no subclassing requirements beyond its initializer.
    #[unsafe(super(WKWebView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MailIvars]
    struct MailView;

    impl MailView {
        /// The conversation scrolls as a whole. Only a wide page moves sideways.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            if event.scrollingDeltaX().abs() > event.scrollingDeltaY().abs() {
                let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
            } else {
                self.ivars().under.scrollWheel(event);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().pressed.set(Some(event.locationInWindow()));
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }

        /// A click opens a picture. Selecting text or dragging does not.
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseUp: event] };
            let end = event.locationInWindow();
            let still = self.ivars().pressed.take().is_some_and(|start| {
                (start.x - end.x).abs() < 4. && (start.y - end.y).abs() < 4.
            });
            if still && event.clickCount() == 1 {
                self.report_picture(self.convertPoint_fromView(end, None));
            }
        }

        /// Reader shortcuts keep working after a click in a message.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.ivars().under.keyDown(event);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> Bool {
            let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
            let key = event.charactersIgnoringModifiers().map(|s| s.to_string());
            if flags - NSEventModifierFlags::CapsLock != NSEventModifierFlags::Command || !self.active() {
                return Bool::NO;
            }
            let action = match key.as_deref() {
                Some("c") => sel!(copy:),
                Some("a") => sel!(selectAll:),
                _ => return Bool::NO,
            };
            Bool::new(unsafe { self.tryToPerform_with(action, None) })
        }

        #[unsafe(method(willOpenMenu:withEvent:))]
        fn will_open_menu(&self, menu: &NSMenu, _event: &NSEvent) {
            for item in menu.itemArray() {
                let name: Option<Retained<NSString>> = unsafe { msg_send![&item, identifier] };
                let name = name.map(|s| s.to_string()).unwrap_or_default();
                if !matches!(
                    name.as_str(),
                    "WKMenuItemIdentifierCopy"
                        | "WKMenuItemIdentifierCopyImage" | "WKMenuItemIdentifierLookUp"
                        | "WKMenuItemIdentifierTranslate"
                ) {
                    menu.removeItem(&item);
                }
            }
            self.add_commands(menu);
        }

        #[unsafe(method(rustyCommand:))]
        fn command(&self, item: &NSMenuItem) {
            let ivars = self.ivars();
            let _ = ivars
                .events
                .try_send(Event::Command(ivars.key.clone(), item.title().to_string()));
        }
    }
);

impl MailView {
    fn report_picture(&self, place: NSPoint) {
        let events = self.ivars().events.clone();
        let done = block2::RcBlock::new(move |value: *mut AnyObject, _error: *mut NSError| {
            // SAFETY: WebKit passes a valid object or null.
            let source = unsafe { value.as_ref() }
                .and_then(|v| v.downcast_ref::<NSString>())
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            if let Some(source) = source {
                let _ = events.try_send(Event::Picture(source));
            }
        });
        let script = PICTURE
            .replace('X', &place.x.to_string())
            .replace('Y', &place.y.to_string());
        unsafe {
            self.evaluateJavaScript_completionHandler(&NSString::from_str(&script), Some(&done));
        }
    }

    fn add_commands(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        let commands = self.ivars().commands.borrow();
        menu.setAutoenablesItems(false);
        if menu.numberOfItems() > 0 && !commands.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        for (label, enabled) in commands.iter() {
            if label.is_empty() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            }
            // SAFETY: the action takes the item, and the view outlives its menu.
            let item = unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(label),
                    Some(sel!(rustyCommand:)),
                    &NSString::new(),
                );
                item.setTarget(Some(self));
                item
            };
            item.setEnabled(*enabled);
            menu.addItem(&item);
        }
    }

    fn new(
        under: &NSView,
        frame: NSRect,
        key: String,
        events: async_channel::Sender<Event>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            config
                .defaultWebpagePreferences()
                .setAllowsContentJavaScript(false);
            let this = Self::alloc(mtm).set_ivars(MailIvars {
                key,
                events,
                commands: RefCell::default(),
                under: under.retain(),
                pressed: Cell::default(),
            });
            let this: Retained<Self> =
                msg_send![super(this), initWithFrame: frame, configuration: &*config];
            this.setAllowsLinkPreview(false);
            // Files dropped here belong to the draft around this page.
            this.unregisterDraggedTypes();
            this
        }
    }

    /// Whether this page or something inside it has the keyboard.
    fn active(&self) -> bool {
        let mut next = self.window().and_then(|w| w.firstResponder());
        while let Some(responder) = next {
            if std::ptr::eq(
                Retained::as_ptr(&responder),
                (self as *const Self).cast::<NSResponder>(),
            ) {
                return true;
            }
            next = unsafe { responder.nextResponder() };
        }
        false
    }

    /// Hand the keyboard back before the view goes away.
    fn release_keyboard(&self) {
        if self.active()
            && let Some(window) = self.window()
        {
            window.makeFirstResponder(Some(&self.ivars().under));
        }
    }
}

struct GuardIvars {
    key: String,
    events: async_channel::Sender<Event>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = GuardIvars]
    struct Guard;

    unsafe impl NSObjectProtocol for Guard {}

    unsafe impl WKNavigationDelegate for Guard {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            _view: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let address = unsafe { action.request() }
                .URL()
                .and_then(|url| url.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if unsafe { action.navigationType() } == WKNavigationType::LinkActivated {
                let _ = self.ivars().events.try_send(Event::Link(address));
            } else if address == "about:blank" {
                handler.call((WKNavigationActionPolicy::Allow,));
                return;
            }
            handler.call((WKNavigationActionPolicy::Cancel,));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            measure(view, &self.ivars().key, &self.ivars().events);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn terminated(&self, _view: &WKWebView) {
            let _ = self
                .ivars()
                .events
                .try_send(Event::Lost(self.ivars().key.clone()));
        }
    }
);

fn measure(view: &WKWebView, key: &str, events: &async_channel::Sender<Event>) {
    let (key, events) = (key.to_owned(), events.clone());
    let done = block2::RcBlock::new(move |value: *mut AnyObject, _error: *mut NSError| {
        // SAFETY: WebKit passes a valid object or null.
        let height = unsafe { value.as_ref() }
            .and_then(|v| v.downcast_ref::<NSNumber>())
            .map_or(0., |n| n.doubleValue());
        let _ = events.try_send(if height > 0. {
            Event::Height(key.clone(), height.min(MAX_HEIGHT) as f32)
        } else {
            Event::Lost(key.clone())
        });
    });
    unsafe {
        view.evaluateJavaScript_completionHandler(&NSString::from_str(MEASURE), Some(&done));
    }
}

define_class!(
    // SAFETY: NSView has no subclassing requirements.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct Clip;

    impl Clip {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        /// Only pages take the mouse. Everything between them is the reader's.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.filter(|view| !std::ptr::eq(Retained::as_ptr(view), (self as *const Self).cast()))
        }
    }
);

struct PageView {
    view: Retained<MailView>,
    html: Arc<str>,
    width: f32,
    _guard: Retained<Guard>,
}

impl Drop for PageView {
    fn drop(&mut self) {
        self.view.release_keyboard();
        unsafe { self.view.setNavigationDelegate(None) };
        self.view.removeFromSuperview();
    }
}

pub struct Host {
    under: Retained<NSView>,
    clip: Retained<Clip>,
    pages: HashMap<String, PageView>,
    events: async_channel::Sender<Event>,
    mtm: MainThreadMarker,
}

impl Host {
    /// # Safety
    /// `view` must point to the window's live content drawing view.
    pub unsafe fn new(
        view: NonNull<std::ffi::c_void>,
        events: async_channel::Sender<Event>,
    ) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let under: Retained<NSView> = unsafe { Retained::retain(view.as_ptr().cast()) }?;
        let parent = unsafe { under.superview() }?;
        let clip: Retained<Clip> = unsafe {
            msg_send![super(Clip::alloc(mtm).set_ivars(())), initWithFrame: under.frame()]
        };
        clip.setClipsToBounds(true);
        clip.setHidden(true);
        parent.addSubview(&clip);
        Some(Self {
            under,
            clip,
            pages: HashMap::new(),
            events,
            mtm,
        })
    }

    /// Move pages that are already open. Safe to call while drawing.
    pub fn arrange(&mut self, clip: Area, placements: &[Placement]) {
        let shown = |p: &&Placement| !p.hidden;
        if !placements.iter().any(|p| self.pages.contains_key(&p.key)) {
            self.clip.setHidden(true);
            return;
        }
        let height = self.under.bounds().size.height;
        let [x, y, w, h] = clip.map(f64::from);
        let frame = NSRect::new(NSPoint::new(x, height - y - h), NSSize::new(w, h));
        if let Some(parent) = unsafe { self.under.superview() } {
            self.clip
                .setFrame(parent.convertRect_fromView(frame, Some(&self.under)));
        }
        for (key, page) in &mut self.pages {
            let Some(place) = placements.iter().find(|p| p.key == *key) else {
                page.view.setHidden(true);
                continue;
            };
            page.view.setHidden(false);
            *page.view.ivars().commands.borrow_mut() = place.menu.clone();
            page.view.setAlphaValue(if shown(&place) { 1. } else { 0. });
            page.view.setFrame(local(clip, place.area));
            if (page.width - place.area[2]).abs() > 0.5 {
                page.width = place.area[2];
                measure(&page.view, key, &self.events);
            }
        }
        self.clip.setHidden(false);
    }

    /// Open new pages and close the ones that are far away. Call outside a
    /// window update, since adding views can call back into the window.
    pub fn sync(&mut self, clip: Area, placements: &[Placement]) {
        self.update(clip, placements);
        if self.stranded() {
            self.release();
        }
    }

    fn update(&mut self, clip: Area, placements: &[Placement]) {
        if placements.is_empty() {
            for page in self.pages.values() {
                page.view.release_keyboard();
            }
            self.clip.setHidden(true);
            return;
        }
        self.pages
            .retain(|key, _| placements.iter().any(|p| p.key == *key));
        for place in placements {
            if let Some(page) = self.pages.get_mut(&place.key) {
                if page.html != place.html {
                    page.html = place.html.clone();
                    load(&page.view, &page.html);
                }
                continue;
            }
            let view = MailView::new(
                &self.under,
                local(clip, place.area),
                place.key.clone(),
                self.events.clone(),
                self.mtm,
            );
            let guard = Guard::alloc(self.mtm).set_ivars(GuardIvars {
                key: place.key.clone(),
                events: self.events.clone(),
            });
            let guard: Retained<Guard> = unsafe { msg_send![super(guard), init] };
            unsafe { view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*guard))) };
            self.clip.addSubview(&view);
            load(&view, &place.html);
            self.pages.insert(
                place.key.clone(),
                PageView {
                    view,
                    html: place.html.clone(),
                    width: place.area[2],
                    _guard: guard,
                },
            );
        }
        self.arrange(clip, placements);
    }

    /// Whether a click left the keyboard with a page.
    pub fn focused(&self) -> bool {
        self.pages.values().any(|page| page.view.active())
    }

    /// Hiding a page that had the keyboard leaves it with the window, where
    /// typing reaches nothing.
    fn stranded(&self) -> bool {
        self.under.window().is_some_and(|window| {
            window.firstResponder().is_none_or(|responder| {
                std::ptr::eq(
                    Retained::as_ptr(&responder).cast::<()>(),
                    Retained::as_ptr(&window).cast::<()>(),
                )
            })
        })
    }

    /// Gives the keyboard back to the reader. Call outside a window update.
    pub fn release(&self) {
        if (self.stranded() || self.focused())
            && let Some(window) = self.under.window()
        {
            window.makeFirstResponder(Some(&self.under));
        }
    }

    /// Whether [`Self::sync`] has something to do.
    pub fn stale(&self, placements: &[Placement]) -> bool {
        if self.stranded() {
            return true;
        }
        if placements.is_empty() {
            return self.focused();
        }
        self.pages.len() != placements.len()
            || placements
                .iter()
                .any(|p| self.pages.get(&p.key).is_none_or(|v| v.html != p.html))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.pages.clear();
        self.clip.removeFromSuperview();
    }
}

fn load(view: &WKWebView, html: &str) {
    unsafe { view.loadHTMLString_baseURL(&NSString::from_str(html), None) };
}

fn local(clip: Area, area: Area) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(area[0] - clip[0]), f64::from(area[1] - clip[1])),
        NSSize::new(f64::from(area[2]), f64::from(area[3].max(1.))),
    )
}
