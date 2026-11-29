//! UI Automation for a window whose controls are drawn: screen readers, and the PowerShell checks
//! `CLAUDE.md` describes, see buttons, rows, tabs, check boxes and drop-downs by name.
//!
//! Lazily activated on the first `WM_GETOBJECT` root request (seeded via `Uia::seed` without
//! raising re-entrant events), and disconnected on `WM_DESTROY` (`Uia::disconnect`). After every
//! frame while active, `snapshot` turns the element tree into an `AccessTree`: elements with a
//! role, every interactive one, and static text outside interactive ones, nested as they are on
//! screen (plain layout boxes are skipped). The window answers `WM_GETOBJECT` with a fragment root
//! (`Root`) whose children are `Node` fragments, looked up by element id in the latest snapshot,
//! so they never hold a stale element; actions reject stale or disabled nodes before posting.
//!
//! Patterns: Invoke (buttons), SelectionItem (rows, nav items, tabs), Toggle (check boxes,
//! switches), ExpandCollapse and Value (drop-downs), Value (text boxes), RangeValue (sliders).
//! Acting on one posts `WM_UIA_ACTION` to the window, which handles it on the UI thread as a click
//! would be (a slider's new value rides in `wparam` above the action). A text box's Value is
//! its text; setting it keeps the new text in the shared state (`Uia::take_text`) and posts
//! `Action::SetText`, which the window types over the box's text.
//!
//! Providers use COM threading: UI Automation calls them on the UI thread.

#![allow(
    non_upper_case_globals,
    reason = "Windows' own names for the property, pattern and direction ids, matched as patterns"
)]

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_LeafNode, IExpandCollapseProvider, IExpandCollapseProvider_Impl,
    IInvokeProvider, IInvokeProvider_Impl, IRangeValueProvider, IRangeValueProvider_Impl,
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, ISelectionItemProvider, ISelectionItemProvider_Impl,
    IToggleProvider, IToggleProvider_Impl, IValueProvider, IValueProvider_Impl, NavigateDirection,
    NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, ProviderOptions,
    ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading, ToggleState,
    ToggleState_Off, ToggleState_On, UIA_AutomationFocusChangedEventId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId,
    UIA_EditControlTypeId, UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_HelpTextPropertyId, UIA_InvokePatternId,
    UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_ListItemControlTypeId,
    UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_RangeValuePatternId, UIA_SelectionItemPatternId, UIA_SliderControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId, UIA_ValuePatternId,
    UiaAppendRuntimeId, UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRect,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{
    BOOL, BSTR, ComObjectInterface, Error, HRESULT, IUnknown, Interface, PCWSTR, Result, implement,
};

use super::el::{El, Font, Kind, Rect, Role};
use super::input::Frame;
use super::layout::Placed;

/// Posted to the window when UI Automation acts on an element: `wparam` is an `Action`,
/// `lparam` the element's id.
pub const WM_UIA_ACTION: u32 = WM_APP + 2;

/// What UI Automation asked an element to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Invoke = 0,
    Focus = 1,
    Expand = 2,
    Collapse = 3,
    /// A slider's new value, in `wparam` above the action's byte.
    SetValue = 4,
    /// A text box's new text, kept in the shared state (`Uia::take_text`).
    SetText = 5,
}

impl Action {
    /// The action in `wparam`'s low byte.
    pub fn from_wparam(value: usize) -> Option<Self> {
        [
            Self::Invoke,
            Self::Focus,
            Self::Expand,
            Self::Collapse,
            Self::SetValue,
            Self::SetText,
        ]
        .into_iter()
        .find(|action| *action as usize == value & 0xFF)
    }
}

/// UIA_E_ELEMENTNOTENABLED: the element is disabled.
const ELEMENT_NOT_ENABLED: HRESULT = HRESULT(0x8004_0200_u32 as i32);

/// UIA_E_ELEMENTNOTAVAILABLE: the element is gone from the window.
const ELEMENT_NOT_AVAILABLE: HRESULT = HRESULT(0x8004_0201_u32 as i32);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccessNode {
    pub id: u64,
    pub parent: usize,
    pub children: Vec<usize>,
    pub role: Role,
    pub name: String,
    pub help: String,
    /// Client DIPs.
    pub rect: Rect,
    pub offscreen: bool,
    pub enabled: bool,
    pub focusable: bool,
    pub selected: bool,
    /// A drop-down's picked item, or a text box's text.
    pub value: Option<String>,
    pub expanded: bool,
    /// A slider's value, minimum and maximum.
    pub range: Option<(u32, u32, u32)>,
}

/// The accessible elements of the last frame. Node 0 is the window itself.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessTree {
    pub nodes: Vec<AccessNode>,
    pub focus: Option<u64>,
    /// Pixels per DIP, and the client area's origin on the screen, in pixels.
    pub scale: f32,
    pub origin: (f32, f32),
}

impl Default for AccessTree {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            focus: None,
            scale: 1.0,
            origin: (0.0, 0.0),
        }
    }
}

impl AccessTree {
    fn index(&self, id: u64) -> Option<usize> {
        self.nodes.iter().position(|node| node.id == id && id != 0)
    }

    fn screen_rect(&self, rect: Rect) -> UiaRect {
        UiaRect {
            left: f64::from(self.origin.0 + rect.x * self.scale),
            top: f64::from(self.origin.1 + rect.y * self.scale),
            width: f64::from(rect.w * self.scale),
            height: f64::from(rect.h * self.scale),
        }
    }
}

/// The accessible elements of `frame`, nested as on screen.
pub fn snapshot<M: Clone>(
    frame: &Frame<M>,
    focus: Option<u64>,
    open_dropdown: Option<u64>,
) -> AccessTree {
    let mut tree = AccessTree {
        nodes: vec![AccessNode {
            role: Role::Group,
            enabled: true,
            ..AccessNode::default()
        }],
        focus,
        scale: 1.0,
        origin: (0.0, 0.0),
    };
    walk(
        &frame.root,
        &frame.placed,
        0,
        false,
        open_dropdown,
        &mut tree,
    );
    tree
}

fn walk<M>(
    el: &El<M>,
    placed: &Placed,
    parent: usize,
    inside_control: bool,
    open: Option<u64>,
    tree: &mut AccessTree,
) {
    let interactive = el.is_interactive();
    let is_text = matches!(&el.kind, Kind::Text(spec) if spec.font != Font::Icons && !spec.text.trim().is_empty());
    let accessible = el.role != Role::None || interactive || (is_text && !inside_control);
    let mut here = parent;
    if accessible {
        let role = match el.role {
            Role::None if interactive => Role::Button,
            Role::None => Role::Text,
            role => role,
        };
        let value = match &el.kind {
            Kind::DropDown {
                items, selected, ..
            } => selected.and_then(|i| items.get(i)).cloned(),
            Kind::Slider { value, unit, .. } => Some(format!("{value}{unit}")),
            Kind::Pad {
                label: Some(text), ..
            } => Some(text.to_string()),
            Kind::Edit { text, .. } => Some(text.clone()),
            _ => None,
        };
        let range = match &el.kind {
            Kind::Slider {
                value, min, max, ..
            } => Some((*value, *min, *max)),
            _ => None,
        };
        tree.nodes.push(AccessNode {
            id: placed.id,
            parent,
            children: Vec::new(),
            role,
            // A group (a card) is named only when given a name: its first text belongs to the
            // control inside it, which a name search should find instead.
            name: if role == Role::Group {
                el.name.clone().unwrap_or_default()
            } else {
                el.accessible_name()
            },
            help: el.tooltip.clone().unwrap_or_default(),
            rect: placed.rect,
            offscreen: placed.clip.is_empty(),
            enabled: el.enabled,
            focusable: interactive,
            selected: el.selected,
            value,
            expanded: open == Some(placed.id),
            range,
        });
        here = tree.nodes.len() - 1;
        tree.nodes[parent].children.push(here);
    }
    for (child, child_placed) in el.children.iter().zip(&placed.children) {
        walk(
            child,
            child_placed,
            here,
            inside_control || interactive,
            open,
            tree,
        );
    }
}

struct Shared {
    hwnd: isize,
    tree: Mutex<AccessTree>,
    /// Text boxes' new text from SetValue, by element id, until the window takes it.
    texts: Mutex<Vec<(u64, String)>>,
}

impl Shared {
    fn with<R>(&self, f: impl FnOnce(&AccessTree) -> R) -> R {
        match self.tree.lock() {
            Ok(tree) => f(&tree),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    fn post(&self, action: Action, id: u64) {
        self.post_value(action, id, 0);
    }

    /// Posts an action with a value above its byte (a slider's new value).
    fn post_value(&self, action: Action, id: u64, value: u32) {
        // SAFETY: posting to the window this provider belongs to; a window that is gone makes
        // the call fail, which is ignored.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_UIA_ACTION,
                WPARAM(action as usize | (value as usize) << 8),
                LPARAM(id as isize),
            )
        };
    }

    fn fragment(self: &Arc<Self>, index: usize) -> IRawElementProviderFragment {
        if index == 0 {
            Root {
                shared: Arc::clone(self),
            }
            .into()
        } else {
            // A node the tree no longer has (it was rebuilt meanwhile) gets id 0, which `index`
            // finds nowhere: its calls then fail as for any element gone.
            let id = self.with(|tree| tree.nodes.get(index).map_or(0, |node| node.id));
            Node {
                shared: Arc::clone(self),
                id,
            }
            .into()
        }
    }
}

/// The window's UI Automation provider.
pub struct Uia {
    shared: Arc<Shared>,
    root: IRawElementProviderSimple,
    /// True once a UIA client has queried the window via `WM_GETOBJECT`; before that, `layout()`
    /// skips snapshotting the element tree on every frame.
    active: Cell<bool>,
}

impl Uia {
    pub fn new(hwnd: isize) -> Self {
        let shared = Arc::new(Shared {
            hwnd,
            tree: Mutex::new(AccessTree::default()),
            texts: Mutex::new(Vec::new()),
        });
        let root = Root {
            shared: Arc::clone(&shared),
        }
        .into();
        Self {
            shared,
            root,
            active: Cell::new(false),
        }
    }

    /// Whether a UIA client has requested the window's provider.
    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    /// Marks UIA as active (called when `WM_GETOBJECT` arrives for `UiaRootObjectId`).
    pub fn activate(&self) {
        self.active.set(true);
    }

    /// Disconnects all UIA providers for `hwnd` during window teardown (`WM_DESTROY`) so
    /// out-of-process clients cannot invoke callbacks on a destroyed or recycled handle.
    pub fn disconnect(&self, hwnd: isize) {
        self.active.set(false);
        {
            let mut current = match self.shared.tree.lock() {
                Ok(current) => current,
                Err(poisoned) => poisoned.into_inner(),
            };
            *current = AccessTree::default();
        }
        // SAFETY: passing wParam=0, lParam=0, el=None is Microsoft's documented teardown call for
        // disconnecting server-side UIA providers when `hwnd` is destroyed.
        let _ = unsafe {
            UiaReturnRawElementProvider(HWND(hwnd as *mut _), WPARAM(0), LPARAM(0), None)
        };
    }

    /// The text SetValue gave text box `id` (`Action::SetText`), taken once.
    pub fn take_text(&self, id: u64) -> Option<String> {
        let mut texts = match self.shared.texts.lock() {
            Ok(texts) => texts,
            Err(poisoned) => poisoned.into_inner(),
        };
        let at = texts.iter().rposition(|(of, _)| *of == id)?;
        let (_, text) = texts.remove(at);
        texts.retain(|(of, _)| *of != id);
        Some(text)
    }

    /// Stores an initial snapshot without raising automation events (safe inside `WM_GETOBJECT`).
    pub fn seed(&self, tree: AccessTree) {
        let mut current = match self.shared.tree.lock() {
            Ok(current) => current,
            Err(poisoned) => poisoned.into_inner(),
        };
        *current = tree;
    }

    /// Replaces the snapshot; raises a focus event when the keyboard focus moved.
    pub fn update(&self, tree: AccessTree) {
        let moved = {
            let mut current = match self.shared.tree.lock() {
                Ok(current) => current,
                Err(poisoned) => poisoned.into_inner(),
            };
            let moved = current.focus != tree.focus;
            *current = tree;
            moved.then_some(current.focus).flatten()
        };
        if let Some(id) = moved {
            let node: IRawElementProviderSimple = Node {
                shared: Arc::clone(&self.shared),
                id,
            }
            .into();
            // SAFETY: `node` is a live provider; a failure only means nobody listens.
            let _ = unsafe { UiaRaiseAutomationEvent(&node, UIA_AutomationFocusChangedEventId) };
        }
    }

    /// Answers `WM_GETOBJECT` for the window's root, else `None` (default processing).
    pub fn get_object(&self, hwnd: isize, wparam: usize, lparam: isize) -> Option<isize> {
        if !Self::is_root_request(lparam) {
            return None;
        }
        // SAFETY: the window's own handle and the message's parameters, with a live provider.
        let result = unsafe {
            UiaReturnRawElementProvider(
                HWND(hwnd as *mut _),
                WPARAM(wparam),
                LPARAM(lparam),
                &self.root,
            )
        };
        Some(result.0)
    }

    /// Whether a `WM_GETOBJECT` `lparam` asks for the UI Automation fragment root.
    pub fn is_root_request(lparam: isize) -> bool {
        lparam as i32 == UiaRootObjectId
    }
}

/// Frees an allocated `SAFEARRAY` if populating it fails before handing ownership to UIA.
struct SafeArrayGuard(*mut SAFEARRAY);

impl SafeArrayGuard {
    fn into_raw(mut self) -> *mut SAFEARRAY {
        let raw = self.0;
        self.0 = std::ptr::null_mut();
        raw
    }
}

impl Drop for SafeArrayGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from `SafeArrayCreateVector` and ownership was not transferred.
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
struct Root {
    shared: Arc<Shared>,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, _property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        // The window's own name and type come from its host provider.
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        host_of(self.shared.hwnd)
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        // No tree before the first layout (a window that opens minimized): no children yet.
        let child = self.shared.with(|tree| {
            let root = tree.nodes.first()?;
            match direction {
                NavigateDirection_FirstChild => root.children.first().copied(),
                NavigateDirection_LastChild => root.children.last().copied(),
                _ => None,
            }
        });
        child
            .map(|index| self.shared.fragment(index))
            .ok_or_else(Error::empty)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        // The host provider gives the window's.
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        // The host provider gives the window's.
        Ok(UiaRect::default())
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root {
            shared: Arc::clone(&self.shared),
        }
        .into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let found = self.shared.with(|tree| {
            let scale = if tree.scale > 0.0 { tree.scale } else { 1.0 };
            let px = (x as f32 - tree.origin.0) / scale;
            let py = (y as f32 - tree.origin.1) / scale;
            // The last node containing the point is the innermost and topmost.
            tree.nodes
                .iter()
                .enumerate()
                .skip(1)
                .rev()
                .find(|(_, node)| !node.offscreen && node.rect.contains(px, py))
                .map(|(index, _)| index)
        });
        Ok(self.shared.fragment(found.unwrap_or(0)))
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let focus = self
            .shared
            .with(|tree| tree.focus.and_then(|id| tree.index(id)));
        focus
            .map(|index| self.shared.fragment(index))
            .ok_or_else(Error::empty)
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    ISelectionItemProvider,
    IToggleProvider,
    IExpandCollapseProvider,
    IValueProvider,
    IRangeValueProvider
)]
struct Node {
    shared: Arc<Shared>,
    id: u64,
}

impl Node_Impl {
    fn node(&self) -> Result<AccessNode> {
        self.shared
            .with(|tree| tree.index(self.id).map(|index| tree.nodes[index].clone()))
            .ok_or_else(|| Error::from_hresult(ELEMENT_NOT_AVAILABLE))
    }
}

fn host_of(hwnd: isize) -> Result<IRawElementProviderSimple> {
    // SAFETY: `hwnd` is a window of this process.
    unsafe { UiaHostProviderFromHwnd(HWND(hwnd as *mut _)) }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let node = self.node()?;
        let supported = match node.role {
            Role::Button | Role::MenuItem => pattern == UIA_InvokePatternId,
            Role::ListItem | Role::GridItem | Role::Tab => pattern == UIA_SelectionItemPatternId,
            Role::CheckBox => pattern == UIA_TogglePatternId,
            Role::ComboBox => {
                pattern == UIA_ExpandCollapsePatternId || pattern == UIA_ValuePatternId
            }
            Role::Edit => pattern == UIA_ValuePatternId,
            Role::Slider => {
                (pattern == UIA_RangeValuePatternId && node.range.is_some())
                    || (pattern == UIA_ValuePatternId && node.value.is_some())
            }
            _ => false,
        };
        if !supported {
            return Err(Error::empty());
        }
        let unknown: IUnknown = match pattern {
            UIA_InvokePatternId => {
                ComObjectInterface::<IInvokeProvider>::as_interface_ref(self).cast()?
            }
            UIA_SelectionItemPatternId => {
                ComObjectInterface::<ISelectionItemProvider>::as_interface_ref(self).cast()?
            }
            UIA_TogglePatternId => {
                ComObjectInterface::<IToggleProvider>::as_interface_ref(self).cast()?
            }
            UIA_ExpandCollapsePatternId => {
                ComObjectInterface::<IExpandCollapseProvider>::as_interface_ref(self).cast()?
            }
            UIA_RangeValuePatternId => {
                ComObjectInterface::<IRangeValueProvider>::as_interface_ref(self).cast()?
            }
            _ => ComObjectInterface::<IValueProvider>::as_interface_ref(self).cast()?,
        };
        Ok(unknown)
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let node = self.node()?;
        let focus = self.shared.with(|tree| tree.focus);
        Ok(match property {
            UIA_ControlTypePropertyId => VARIANT::from(
                match node.role {
                    Role::Button => UIA_ButtonControlTypeId,
                    Role::ListItem | Role::GridItem => UIA_ListItemControlTypeId,
                    Role::Tab => UIA_TabItemControlTypeId,
                    Role::CheckBox => UIA_CheckBoxControlTypeId,
                    Role::ComboBox => UIA_ComboBoxControlTypeId,
                    Role::Edit => UIA_EditControlTypeId,
                    Role::Group => UIA_GroupControlTypeId,
                    Role::Slider => UIA_SliderControlTypeId,
                    Role::MenuItem => UIA_MenuItemControlTypeId,
                    Role::Text | Role::None => UIA_TextControlTypeId,
                }
                .0,
            ),
            UIA_NamePropertyId => VARIANT::from(node.name.as_str()),
            UIA_HelpTextPropertyId if !node.help.is_empty() => VARIANT::from(node.help.as_str()),
            UIA_IsEnabledPropertyId => VARIANT::from(node.enabled),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(node.focusable && node.enabled),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(focus == Some(node.id)),
            UIA_IsOffscreenPropertyId => VARIANT::from(node.offscreen),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // Only the fragment root has a host (the window).
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let target = self.shared.with(|tree| {
            let index = tree.index(self.id)?;
            let node = &tree.nodes[index];
            let siblings = &tree.nodes[node.parent].children;
            let at = siblings.iter().position(|i| *i == index)?;
            match direction {
                NavigateDirection_Parent => Some(node.parent),
                NavigateDirection_FirstChild => node.children.first().copied(),
                NavigateDirection_LastChild => node.children.last().copied(),
                NavigateDirection_NextSibling => siblings.get(at + 1).copied(),
                NavigateDirection_PreviousSibling => at.checked_sub(1).map(|i| siblings[i]),
                _ => None,
            }
        });
        target
            .map(|index| self.shared.fragment(index))
            .ok_or_else(Error::empty)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let parts = [
            UiaAppendRuntimeId as i32,
            self.id as i32,
            (self.id >> 32) as i32,
        ];
        // SAFETY: a one-dimensional array of 3 four-byte integers; freed by `guard` on error or by
        // UI Automation once returned.
        let array = unsafe { SafeArrayCreateVector(VT_I4, 0, parts.len() as u32) };
        if array.is_null() {
            return Err(Error::from_hresult(HRESULT(0x8007_000E_u32 as i32)));
        }
        let guard = SafeArrayGuard(array);
        for (index, part) in parts.iter().enumerate() {
            let index = index as i32;
            // SAFETY: `index` is inside the array just created, which holds 4-byte integers.
            unsafe { SafeArrayPutElement(guard.0, &index, std::ptr::from_ref(part).cast()) }?;
        }
        Ok(guard.into_raw())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let node = self.node()?;
        if node.offscreen {
            return Ok(UiaRect::default());
        }
        Ok(self.shared.with(|tree| tree.screen_rect(node.rect)))
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        let node = self.node()?;
        if !node.enabled {
            return Err(Error::from_hresult(ELEMENT_NOT_ENABLED));
        }
        self.shared.post(Action::Focus, self.id);
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root {
            shared: Arc::clone(&self.shared),
        }
        .into())
    }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> Result<()> {
        let node = self.node()?;
        if !node.enabled {
            return Err(Error::from_hresult(ELEMENT_NOT_ENABLED));
        }
        self.shared.post(Action::Invoke, self.id);
        Ok(())
    }
}

impl ISelectionItemProvider_Impl for Node_Impl {
    fn Select(&self) -> Result<()> {
        IInvokeProvider_Impl::Invoke(self)
    }
    fn AddToSelection(&self) -> Result<()> {
        IInvokeProvider_Impl::Invoke(self)
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        Ok(())
    }
    fn IsSelected(&self) -> Result<BOOL> {
        Ok(self.node()?.selected.into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> Result<()> {
        IInvokeProvider_Impl::Invoke(self)
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(if self.node()?.selected {
            ToggleState_On
        } else {
            ToggleState_Off
        })
    }
}

impl IExpandCollapseProvider_Impl for Node_Impl {
    fn Expand(&self) -> Result<()> {
        let node = self.node()?;
        if !node.enabled {
            return Err(Error::from_hresult(ELEMENT_NOT_ENABLED));
        }
        self.shared.post(Action::Expand, self.id);
        Ok(())
    }
    fn Collapse(&self) -> Result<()> {
        let _ = self.node()?;
        self.shared.post(Action::Collapse, self.id);
        Ok(())
    }
    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        let node = self.node()?;
        Ok(match node.role {
            Role::ComboBox if node.expanded => ExpandCollapseState_Expanded,
            Role::ComboBox => ExpandCollapseState_Collapsed,
            _ => ExpandCollapseState_LeafNode,
        })
    }
}

/// UIA_E_INVALIDOPERATION.
const INVALID_OPERATION: HRESULT = HRESULT(0x8013_1509_u32 as i32);

impl IValueProvider_Impl for Node_Impl {
    /// A text box takes the text as if typed over its own (`Action::SetText`); a drop-down's
    /// item is picked through ExpandCollapse instead.
    fn SetValue(&self, value: &PCWSTR) -> Result<()> {
        let editable = self
            .node()
            .is_ok_and(|node| node.role == Role::Edit && node.enabled);
        if !editable {
            return Err(Error::from_hresult(INVALID_OPERATION));
        }
        // SAFETY: UI Automation passes a valid, null-terminated wide string for the call.
        let Ok(text) = (unsafe { value.to_string() }) else {
            return Err(Error::from_hresult(INVALID_OPERATION));
        };
        match self.shared.texts.lock() {
            Ok(mut texts) => texts.push((self.id, text)),
            Err(poisoned) => poisoned.into_inner().push((self.id, text)),
        }
        self.shared.post(Action::SetText, self.id);
        Ok(())
    }
    fn Value(&self) -> Result<BSTR> {
        let node = self.node()?;
        Ok(BSTR::from(node.value.unwrap_or_default().as_str()))
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        let node = self.node()?;
        Ok((node.role != Role::Edit || !node.enabled).into())
    }
}

impl Node_Impl {
    /// A slider's value, minimum and maximum.
    fn range(&self) -> Result<(u32, u32, u32)> {
        self.node()?
            .range
            .ok_or_else(|| Error::from_hresult(INVALID_OPERATION))
    }
}

impl IRangeValueProvider_Impl for Node_Impl {
    /// Like dragging the slider there and letting go.
    fn SetValue(&self, value: f64) -> Result<()> {
        let node = self.node()?;
        if !node.enabled {
            return Err(Error::from_hresult(ELEMENT_NOT_ENABLED));
        }
        match node.range {
            Some((_, min, max)) if value >= f64::from(min) && value <= f64::from(max) => {
                self.shared
                    .post_value(Action::SetValue, self.id, value.round() as u32);
                Ok(())
            }
            // E_INVALIDARG: outside the range.
            Some(_) => Err(Error::from_hresult(HRESULT(0x8007_0057_u32 as i32))),
            None => Err(Error::from_hresult(INVALID_OPERATION)),
        }
    }
    fn Value(&self) -> Result<f64> {
        Ok(f64::from(self.range()?.0))
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok((!self.node()?.enabled).into())
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(f64::from(self.range()?.2))
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(f64::from(self.range()?.1))
    }
    fn LargeChange(&self) -> Result<f64> {
        let (_, min, max) = self.range()?;
        Ok(f64::from((max.saturating_sub(min) / 10).max(1)))
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::el::{El, Rect, col, pad};
    use crate::ui::layout::{Layout, Measure};
    use std::collections::HashMap;

    struct ZeroMeasure;
    impl Measure for ZeroMeasure {
        fn text(&self, _spec: &crate::ui::el::TextSpec, _max_width: f32) -> (f32, f32) {
            (0.0, 0.0)
        }
    }

    #[test]
    fn pad_with_value_exposes_slider_role_and_value_in_uia_snapshot() {
        let root: El<()> = col([pad("hue", (0.6, 0.5), |_, _, _| {}, |_| ())
            .horizontal_only()
            .pad_value("217°")
            .role(Role::Slider)
            .name("Accent hue")
            .size(200.0, 18.0)]);
        let scrolls = HashMap::new();
        let placed =
            Layout::new(&ZeroMeasure, &scrolls).place(&root, Rect::new(0.0, 0.0, 300.0, 100.0));
        let frame = Frame { root, placed };
        let tree = snapshot(&frame, None, None);
        let node = tree
            .nodes
            .iter()
            .find(|n| n.name == "Accent hue")
            .expect("pad node present");
        assert_eq!(node.role, Role::Slider);
        assert_eq!(node.value.as_deref(), Some("217°"));
        assert_eq!(node.range, None);
    }
}
