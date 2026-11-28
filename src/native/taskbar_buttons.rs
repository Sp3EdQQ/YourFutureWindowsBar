//! Port of `src/native/taskbar-buttons.ts`: Explorer's taskbar buttons through UI Automation.
//!
//! ITaskbarList caches the task band window the first time an app uses it, so apps started before
//! the dock keep sending overlay badges and progress to Explorer only. Explorer exposes both on each
//! button's HelpText ("1 Unread Notification", "Operation 30 percent complete"), which is what this
//! returns, keyed by the button's AppUserModelID.
//!
//! Explorer raises UIA HelpText property-change events on the button when either changes, and
//! structure-change events when buttons come and go; `watch_explorer_buttons` takes them. UIA calls
//! the handlers on its own threads; they post to the UI thread.

use std::cell::Cell;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationPropertyChangedEventHandler, IUIAutomationPropertyChangedEventHandler_Impl,
    IUIAutomationStructureChangedEventHandler, IUIAutomationStructureChangedEventHandler_Impl, StructureChangeType,
    TreeScope_Descendants, TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId,
    UIA_HelpTextPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID,
};
use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;
use windows::core::{BSTR, PCWSTR, VARIANT, implement, w};

use crate::native::win32::explorer_tray;
use crate::rt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerButton {
    /// AppUserModelID, e.g. "Chrome", "dev.empryo.desktop", or a path for apps without one.
    pub app_id: String,
    pub name: String,
    /// Overlay description and progress text, "" when the button shows neither.
    pub help: String,
}

const BUTTON_CLASS: &str = "Taskbar.TaskListButtonAutomationPeer";

struct Uia {
    automation: IUIAutomation,
    condition: IUIAutomationCondition,
    /// Fetches the three properties with the search, in one cross-process call instead of three per button.
    cache: Option<IUIAutomationCacheRequest>,
}

thread_local! {
    /// One UIA client per thread that asks (the UI thread for the start order, workers otherwise).
    /// Leaked, never released: a thread-local released at exit (after ExitProcess has ended UIA's
    /// own threads) waits for them forever, and the process hangs instead of exiting.
    static UIA: Cell<Option<&'static Uia>> = const { Cell::new(None) };
}

fn create() -> Option<Uia> {
    unsafe {
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let condition = automation
            .CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from(BSTR::from(BUTTON_CLASS)))
            .ok()?;
        let cache = automation.CreateCacheRequest().ok().filter(|c| {
            [UIA_NamePropertyId, UIA_AutomationIdPropertyId, UIA_HelpTextPropertyId]
                .iter()
                .all(|&id| c.AddProperty(id).is_ok())
                // AutomationElementMode_None: only the cached values come back, no live element references.
                && c.SetAutomationElementMode(AutomationElementMode_None).is_ok()
        });
        Some(Uia {
            automation,
            condition,
            cache,
        })
    }
}

fn with_uia<T>(f: impl FnOnce(&Uia) -> Option<T>) -> Option<T> {
    let uia = match UIA.with(Cell::get) {
        Some(u) => u,
        None => {
            let u: &'static Uia = Box::leak(Box::new(create()?));
            UIA.with(|c| c.set(Some(u)));
            u
        }
    };
    f(uia)
}

/// Where the buttons live: the XAML island inside Explorer's taskbar. Asked through the taskbar
/// itself, UIA finds nothing once the dock has hidden it (SW_HIDE); the island still answers.
fn taskbar_root() -> Option<HWND> {
    let tray = explorer_tray()?;
    let bridge = unsafe {
        FindWindowExW(
            tray,
            HWND::default(),
            w!("Windows.UI.Composition.DesktopWindowContentBridge"),
            PCWSTR::null(),
        )
    };
    Some(bridge.ok().filter(|h| !h.is_invalid()).unwrap_or(tray))
}

fn app_id_of(id: &str) -> String {
    match id.get(..6) {
        Some(p) if p.eq_ignore_ascii_case("appid:") => id[6..].trim_start().to_string(),
        _ => id.to_string(),
    }
}

fn text(value: windows::core::Result<BSTR>) -> String {
    value.map(|b| b.to_string()).unwrap_or_default()
}

/// Explorer's task list buttons, or None when they cannot be read (no Explorer taskbar, no UIA).
/// Blocking (one cross-process search, 15–20 ms): call it off the UI thread where it can wait.
pub fn read_explorer_buttons() -> Option<Vec<ExplorerButton>> {
    let root = taskbar_root()?;
    with_uia(|uia| unsafe {
        let root = uia.automation.ElementFromHandle(root).ok()?;
        let array = match &uia.cache {
            Some(cache) => root.FindAllBuildCache(TreeScope_Descendants, &uia.condition, cache),
            None => root.FindAll(TreeScope_Descendants, &uia.condition),
        }
        .ok()?;
        let length = array.Length().ok()?;
        let cached = uia.cache.is_some();
        let mut buttons = Vec::with_capacity(length.max(0) as usize);
        for i in 0..length {
            let Ok(e) = array.GetElement(i) else { continue };
            let (id, name, help) = if cached {
                (e.CachedAutomationId(), e.CachedName(), e.CachedHelpText())
            } else {
                (e.CurrentAutomationId(), e.CurrentName(), e.CurrentHelpText())
            };
            buttons.push(ExplorerButton {
                app_id: app_id_of(&text(id)),
                name: text(name),
                help: text(help),
            });
        }
        Some(buttons)
    })
}

/// The button a HelpText event came from, with the new HelpText; None when the sender is no task list button.
fn button_of(sender: &IUIAutomationElement, help: String) -> Option<ExplorerButton> {
    unsafe {
        if text(sender.CurrentClassName()) != BUTTON_CLASS {
            return None;
        }
        let id = text(sender.CurrentAutomationId());
        if id.is_empty() {
            return None;
        }
        Some(ExplorerButton {
            app_id: app_id_of(&id),
            name: text(sender.CurrentName()),
            help,
        })
    }
}

#[implement(IUIAutomationPropertyChangedEventHandler)]
struct PropertySink {
    changed: fn(),
    help_changed: fn(ExplorerButton),
}

impl IUIAutomationPropertyChangedEventHandler_Impl for PropertySink_Impl {
    fn HandlePropertyChangedEvent(
        &self,
        sender: Option<&IUIAutomationElement>,
        _property: UIA_PROPERTY_ID,
        value: &VARIANT,
    ) -> windows::core::Result<()> {
        // The new value is a string, or empty when the button shows nothing any more.
        let help = if value.is_empty() {
            Some(String::new())
        } else {
            BSTR::try_from(value).ok().map(|b| b.to_string())
        };
        let button = sender.zip(help).and_then(|(s, help)| button_of(s, help));
        let (changed, help_changed) = (self.changed, self.help_changed);
        match button {
            Some(b) => rt::post(move || help_changed(b)),
            None => rt::post(changed),
        }
        Ok(())
    }
}

#[implement(IUIAutomationStructureChangedEventHandler)]
struct StructureSink {
    changed: fn(),
}

impl IUIAutomationStructureChangedEventHandler_Impl for StructureSink_Impl {
    fn HandleStructureChangedEvent(
        &self,
        _sender: Option<&IUIAutomationElement>,
        _change: StructureChangeType,
        _runtime_id: *const SAFEARRAY,
    ) -> windows::core::Result<()> {
        rt::post(self.changed);
        Ok(())
    }
}

/// A subscription to Explorer's buttons; dropping it unsubscribes (on a worker: removing UIA
/// handlers blocks, and can deadlock on a UI thread).
pub struct ExplorerWatch(Option<Handlers>);

struct Handlers {
    automation: IUIAutomation,
    root: IUIAutomationElement,
    property: IUIAutomationPropertyChangedEventHandler,
    structure: IUIAutomationStructureChangedEventHandler,
}

// The UIA client is free-threaded: its objects may be used and released from any thread of the
// multithreaded apartment, which is where the service registers and drops them.
unsafe impl Send for Handlers {}

impl Drop for Handlers {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .automation
                .RemovePropertyChangedEventHandler(&self.root, &self.property);
            let _ = self
                .automation
                .RemoveStructureChangedEventHandler(&self.root, &self.structure);
        }
    }
}

impl Drop for ExplorerWatch {
    fn drop(&mut self) {
        let Some(handlers) = self.0.take() else { return };
        if rt::is_ui_thread() {
            rt::spawn_detached(move || drop(handlers));
        }
    }
}

/// Calls `help_changed` (on the UI thread) with the button whose HelpText (badge, progress) Explorer
/// changed, and `changed` when buttons come and go or a change cannot be pinned to one button.
/// The sender's properties are read during the event, so a progress tick costs three property reads
/// of that one button instead of a search of the whole taskbar. None when Explorer's taskbar or UIA
/// is not there (watch again once Explorer restarts). Blocking: call it on a worker (UIA wants its
/// handlers added and removed outside a UI thread).
pub fn watch_explorer_buttons(changed: fn(), help_changed: fn(ExplorerButton)) -> Option<ExplorerWatch> {
    let root = taskbar_root()?;
    let automation = with_uia(|uia| Some(uia.automation.clone()))?;
    unsafe {
        let root = automation.ElementFromHandle(root).ok()?;
        let property: IUIAutomationPropertyChangedEventHandler = PropertySink { changed, help_changed }.into();
        let structure: IUIAutomationStructureChangedEventHandler = StructureSink { changed }.into();
        let added = automation
            .AddPropertyChangedEventHandlerNativeArray(
                &root,
                TreeScope_Subtree,
                None,
                &property,
                &[UIA_HelpTextPropertyId],
            )
            .and_then(|_| automation.AddStructureChangedEventHandler(&root, TreeScope_Subtree, None, &structure));
        // Dropping the watch removes whichever handler got added.
        let watch = ExplorerWatch(Some(Handlers {
            automation,
            root,
            property,
            structure,
        }));
        added.ok().map(|_| watch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids() {
        assert_eq!(app_id_of("Appid: Chrome"), "Chrome");
        assert_eq!(app_id_of("appid:dev.empryo.desktop"), "dev.empryo.desktop");
        assert_eq!(app_id_of("Microsoft.Windows.Explorer"), "Microsoft.Windows.Explorer");
    }

    /// Watching and reading at once (needs Explorer's taskbar).
    #[test]
    #[ignore]
    fn watches_and_reads() {
        let mta = || unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        };
        let a = std::thread::spawn(move || {
            mta();
            let w = watch_explorer_buttons(|| eprintln!("changed"), |b| eprintln!("help {b:?}"));
            eprintln!("watch done {}", w.is_some());
            std::thread::sleep(std::time::Duration::from_secs(3));
            drop(w);
            eprintln!("unwatched");
        });
        let b = std::thread::spawn(move || {
            mta();
            eprintln!("read {:?}", read_explorer_buttons().map(|b| b.len()));
        });
        b.join().unwrap();
        a.join().unwrap();
    }

    /// The live taskbar (needs Explorer's taskbar).
    #[test]
    #[ignore]
    fn reads_explorer_buttons() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        eprintln!("{:#?}", read_explorer_buttons());
    }
}
