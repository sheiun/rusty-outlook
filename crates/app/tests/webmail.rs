//! Opens hostile synthetic mail in the real system web view and counts every
//! connection it makes. Runs on the main thread without showing a window.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/desktop/popup.rs"]
mod popup;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/desktop/webmail.rs"]
mod webmail;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::formatted_mail_stays_offline_until_pictures_are_requested();
    mac::context_menu_reports_the_chosen_command();
    println!("test webmail ... ok");
}

#[cfg(target_os = "macos")]
mod mac {
    use super::popup::{Choice, Popup};
    use super::webmail::{Event, Host, Placement};
    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    };
    use objc2_app_kit::{
        NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSMenu,
        NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
    use objc2_web_kit::WKWebView;
    use std::{
        collections::HashMap,
        net::TcpListener,
        ptr::NonNull,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    const AREA: [f32; 4] = [0., 0., 600., 400.];

    define_class!(
        // SAFETY: NSView has no subclassing requirements.
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = std::cell::Cell<usize>]
        struct Drawing;

        impl Drawing {
            #[unsafe(method(scrollWheel:))]
            fn scroll_wheel(&self, _event: &NSEvent) {
                self.ivars().set(self.ivars().get() + 10);
            }

            #[unsafe(method(keyDown:))]
            fn key_down(&self, _event: &NSEvent) {
                self.ivars().set(self.ivars().get() + 1);
            }
        }
    );

    fn pump(time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
        }
    }

    fn event(events: &async_channel::Receiver<Event>) -> Event {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(event) = events.try_recv() {
                return event;
            }
            assert!(Instant::now() < until, "the page did not report");
            pump(Duration::from_millis(20));
        }
    }

    fn height(events: &async_channel::Receiver<Event>) -> f32 {
        match event(events) {
            Event::Height(_, height) => height,
            other => panic!("expected a height, got {other:?}"),
        }
    }

    fn wheel() -> Retained<NSEvent> {
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreateScrollWheelEvent2(
                source: *const std::ffi::c_void,
                unit: u32,
                wheels: u32,
                first: i32,
                second: i32,
                third: i32,
            ) -> *mut objc2_core_graphics::CGEvent;
        }
        unsafe {
            let event = CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 1, -40, 0, 0);
            NSEvent::eventWithCGEvent(&*event).unwrap()
        }
    }

    fn web_view(view: &NSView) -> Option<Retained<WKWebView>> {
        view.subviews().iter().find_map(|child| {
            child
                .clone()
                .downcast::<WKWebView>()
                .ok()
                .or_else(|| web_view(&child))
        })
    }

    fn titles(menu: &NSMenu) -> Vec<String> {
        menu.itemArray()
            .iter()
            .map(|item| item.title().to_string())
            .collect()
    }

    pub fn context_menu_reports_the_chosen_command() {
        let choice = |label: &str, tag| Choice {
            label: label.into(),
            tag,
            ..Default::default()
        };
        let mut more = choice("Move to", None);
        more.children = vec![choice("Archive", Some(7))];
        let (sender, chosen) = async_channel::unbounded();
        let choices = vec![
            choice("Open", Some(0)),
            choice("", None),
            choice("Reply", None),
            more,
        ];
        let popup = Popup::new(choices, sender).unwrap();
        let menu = popup.menu();
        assert_eq!(titles(&menu), ["Open", "", "Reply", "Move to"]);
        assert!(menu.itemAtIndex(1).unwrap().isSeparatorItem());
        assert!(!menu.itemAtIndex(2).unwrap().isEnabled());
        let more = menu.itemAtIndex(3).unwrap();
        assert!(more.isEnabled());
        more.submenu().unwrap().performActionForItemAtIndex(0);
        assert_eq!(chosen.try_recv(), Ok(Some(7)));
        menu.performActionForItemAtIndex(0);
        assert_eq!(chosen.try_recv(), Ok(Some(0)));
    }

    pub fn formatted_mail_stays_offline_until_pictures_are_requested() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            for _ in server.incoming() {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        let mail = format!(
            "<meta http-equiv=refresh content='0;url={base}/refresh'><link rel=preconnect href='{base}'>\
             <link rel=stylesheet href='{base}/css'><style>@import url({base}/import);\
             @font-face{{font-family:x;src:url({base}/font)}}p{{font-family:x;background:url({base}/bg)}}</style>\
             <p>Hello</p><img src='{base}/pixel'><iframe src='{base}/frame'></iframe>\
             <video src='{base}/video' poster='{base}/poster'></video><object data='{base}/object'></object>\
             <script>document.body.innerHTML='<div style=height:4000px>';fetch('{base}/fetch')</script>\
             <img src='data:,' onerror=\"document.body.style.paddingTop='4000px';new Image().src='{base}/js'\">\
             <a href='{base}/link' ping='{base}/ping'>Link</a>"
        );

        let mtm = MainThreadMarker::new().expect("main thread");
        let _app = NSApplication::sharedApplication(mtm);
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(600., 400.));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let content = window.contentView().unwrap();
        let drawing = Drawing::alloc(mtm).set_ivars(Default::default());
        let drawing: Retained<Drawing> = unsafe { msg_send![super(drawing), initWithFrame: frame] };
        content.addSubview(&drawing);
        let (sender, events) = async_channel::unbounded();
        let mut host = unsafe { Host::new(NonNull::from(&*drawing).cast(), sender) }.unwrap();
        // A page that had the keyboard is hidden, as when a reply opens. The
        // keyboard has to return to the reader instead of the window.
        let clicked = Placement {
            key: "clicked".into(),
            html: "<p>Hello</p>".into(),
            area: AREA,
            hidden: false,
            menu: Vec::new(),
        };
        host.sync(AREA, std::slice::from_ref(&clicked));
        let holds = |view: &NSView| {
            window.firstResponder().is_some_and(|responder| {
                std::ptr::eq(
                    Retained::as_ptr(&responder).cast::<()>(),
                    std::ptr::from_ref(view).cast(),
                )
            })
        };
        assert!(holds(&drawing));
        let pages = content.subviews().lastObject().unwrap().subviews();
        assert!(window.makeFirstResponder(Some(&*pages.lastObject().unwrap())));
        assert!(host.focused() && !holds(&drawing));
        host.arrange(AREA, &[]);
        assert!(host.stale(&[]));
        host.sync(AREA, &[]);
        assert!(holds(&drawing) && !host.stale(&[]));
        let mut show = |key: &str, html: &str| {
            let place = Placement {
                key: key.into(),
                html: html.into(),
                area: AREA,
                hidden: false,
                menu: vec![
                    ("Reply".into(), true),
                    (String::new(), false),
                    ("Copy Message Text".into(), false),
                ],
            };
            assert!(host.stale(std::slice::from_ref(&place)));
            host.sync(AREA, std::slice::from_ref(&place));
            assert!(!host.stale(&[place]));
        };
        let page = |body: &str, remote_images| {
            let options = outlook_web::PageOptions {
                remote_images,
                dark: Some(0x202d40),
            };
            outlook_web::page(body, &HashMap::new(), options)
                .unwrap()
                .html
        };

        let clean = page(&mail, false);
        show("clean", &clean);
        let first = height(&events);
        assert!((20. ..400.).contains(&first), "{first}");
        pump(Duration::from_secs(1));
        assert_eq!(count.load(Ordering::SeqCst), 0, "mail contacted a server");

        // The policy and the view hold even if cleaning missed something. Only
        // connection hints escape a policy, so removing links is essential.
        let hint = format!("<link rel=preconnect href='{base}'>");
        assert!(mail.contains(&hint) && !clean.contains("preconnect"));
        let raw = clean.replace(
            "<div id=\"rusty-mail\"",
            &format!("{}<div id=\"rusty-mail\"", mail.replace(&hint, "")),
        );
        assert!(raw.contains("<script>"));
        show("raw", &raw);
        assert!(height(&events) < 1000.);
        pump(Duration::from_secs(1));
        assert_eq!(count.load(Ordering::SeqCst), 0, "mail contacted a server");

        // The reader keeps scrolling and its shortcuts under a page.
        let view = web_view(&content).unwrap();
        let key = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::new(10., 10.),
            NSEventModifierFlags::empty(),
            0.,
            window.windowNumber(),
            None,
            &NSString::from_str("d"),
            &NSString::from_str("d"),
            false,
            2,
        )
        .unwrap();
        view.keyDown(&key);
        assert_eq!(drawing.ivars().get(), 1);
        view.scrollWheel(&wheel());
        assert_eq!(drawing.ivars().get(), 11);

        // The page's own menu loses navigation and gains the reader's commands.
        let menu = NSMenu::new(mtm);
        let reload = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Reload"),
                None,
                &NSString::new(),
            )
        };
        let _: () = unsafe {
            msg_send![&reload, setIdentifier: &*NSString::from_str("WKMenuItemIdentifierReload")]
        };
        let _: () = unsafe { msg_send![&view, willOpenMenu: &*menu, withEvent: &*key] };
        assert_eq!(titles(&menu), ["Reply", "", "Copy Message Text"]);
        assert!(!menu.itemAtIndex(2).unwrap().isEnabled());
        menu.performActionForItemAtIndex(0);
        assert_eq!(event(&events), Event::Command("raw".into(), "Reply".into()));

        // A click is reported and never followed.
        unsafe {
            view.evaluateJavaScript_completionHandler(
                &NSString::from_str("document.querySelector('#rusty-mail a').click()"),
                None,
            )
        };
        assert_eq!(
            event(&events),
            Event::Link(format!("{}{base}/link", outlook_web::LINK))
        );
        pump(Duration::from_millis(500));
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "a click contacted a server"
        );

        // A wide table shrinks to the pane instead of being cut off.
        show(
            "wide",
            &page(
                "<table width=1000><tr><td height=100>Wide</td></tr></table>",
                false,
            ),
        );
        let wide = height(&events);
        assert!((50. ..110.).contains(&wide), "{wide}");

        // A picture wider than the pane keeps its proportions, 1000 by 500 here.
        const DOT: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        for (key, size) in [
            ("attributes", "width=1000 height=500"),
            ("styled", "width=9 style='width:1000px;height:500px'"),
        ] {
            show(key, &page(&format!("<img src='{DOT}' {size}>"), false));
            let picture = height(&events);
            assert!((300. ..340.).contains(&picture), "{key} {picture}");
        }

        // A click on a picture reports it. Links, spacers and drags do not.
        let drawn = "data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22 width=%2240%22 height=%2240%22/%3E";
        show(
            "clicks",
            &page(
                &format!(
                    "<div><img src='{drawn}' width=100 height=100></div>\
                     <div><a href='{base}/link'><img src='{drawn}' width=100 height=100></a></div>\
                     <div><img src='{DOT}' width=100 height=100></div>"
                ),
                false,
            ),
        );
        assert!(height(&events) > 300.);
        let view = web_view(&content).unwrap();
        let mouse = |kind, x: f64, y: f64| {
            let place = view.convertPoint_toView(NSPoint::new(x, y), None);
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind,
                place,
                NSEventModifierFlags::empty(),
                0.,
                window.windowNumber(),
                None,
                0,
                1,
                1.,
            )
            .unwrap()
        };
        let click = |y: f64, moved: f64| {
            view.mouseDown(&mouse(NSEventType::LeftMouseDown, 50., y));
            view.mouseUp(&mouse(NSEventType::LeftMouseUp, 50. + moved, y));
            pump(Duration::from_millis(400));
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|event| matches!(event, Event::Picture(_)))
                .count()
        };
        assert_eq!(click(60., 0.), 1);
        assert_eq!(click(60., 20.), 0);
        assert_eq!(click(170., 0.), 0);
        assert_eq!(click(280., 0.), 0);

        show("pictures", &page(&mail, true));
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) == 0 && Instant::now() < until {
            pump(Duration::from_millis(50));
        }
        assert!(
            count.load(Ordering::SeqCst) > 0,
            "requested pictures did not load"
        );
        drop(host);
        assert!(web_view(&content).is_none());
    }
}
