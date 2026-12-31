//! A system context menu at the pointer. It appears above web views, which
//! cover anything GPUI draws. The menu opens outside a window update, because
//! the system waits inside it until it closes.
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, NSObjectProtocol},
    sel,
};
use objc2_app_kit::{NSEvent, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

/// An empty label is a separator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub label: String,
    pub tag: Option<usize>,
    pub children: Vec<Choice>,
}

pub struct Ivars {
    choices: Vec<Choice>,
    events: async_channel::Sender<Option<usize>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct Popup;

    unsafe impl NSObjectProtocol for Popup {}

    impl Popup {
        #[unsafe(method(show))]
        fn show(&self) {
            let menu = self.menu();
            let place = NSEvent::mouseLocation();
            if !menu.popUpMenuPositioningItem_atLocation_inView(None, place, None) {
                let _ = self.ivars().events.try_send(None);
            }
        }

        #[unsafe(method(choose:))]
        fn choose(&self, item: &NSMenuItem) {
            let _ = self
                .ivars()
                .events
                .try_send(usize::try_from(item.tag()).ok());
        }
    }
);

impl Popup {
    /// Keep the result until it reports a choice, or nothing when dismissed.
    pub fn new(
        choices: Vec<Choice>,
        events: async_channel::Sender<Option<usize>>,
    ) -> Option<Retained<Self>> {
        let mtm = MainThreadMarker::new()?;
        let this = Self::alloc(mtm).set_ivars(Ivars { choices, events });
        // SAFETY: NSObject's plain initializer.
        Some(unsafe { msg_send![super(this), init] })
    }

    pub fn open(&self) {
        // SAFETY: `show` takes no argument.
        unsafe {
            let _: () = msg_send![self, performSelector: sel!(show),
                withObject: None::<&NSObject>, afterDelay: 0f64];
        }
    }

    pub fn menu(&self) -> Retained<NSMenu> {
        self.build(&self.ivars().choices)
    }

    fn build(&self, choices: &[Choice]) -> Retained<NSMenu> {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        for choice in choices {
            if choice.label.is_empty() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            }
            // SAFETY: `choose:` takes the item, and this object outlives the menu.
            let item = unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(&choice.label),
                    Some(sel!(choose:)),
                    &NSString::new(),
                );
                item.setTarget(Some(self));
                item
            };
            item.setTag(choice.tag.and_then(|t| t.try_into().ok()).unwrap_or(-1));
            item.setEnabled(choice.tag.is_some() || !choice.children.is_empty());
            if !choice.children.is_empty() {
                item.setSubmenu(Some(&self.build(&choice.children)));
            }
            menu.addItem(&item);
        }
        menu
    }
}
