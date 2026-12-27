use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use windows::Win32::Foundation::{E_OUTOFMEMORY, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    HeadingLevel_None, IRawElementProviderFragment, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderFragment_Impl,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, NavigateDirection,
    NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, ProviderOptions,
    ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading, UiaAppendRuntimeId,
    UiaHostProviderFromHwnd, UiaRect, UiaReturnRawElementProvider, UiaRootObjectId,
    UIA_AriaRolePropertyId, UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_E_ELEMENTNOTENABLED,
    UIA_EditControlTypeId, UIA_FrameworkIdPropertyId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_HeadingLevelPropertyId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_LocalizedControlTypePropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_PaneControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
    UIA_TableControlTypeId, UIA_TextControlTypeId, UIA_ValueValuePropertyId,
};
use windows_core::{Error, IUnknown, IUnknownImpl, HRESULT};

use crate::web::css::{Display, Position, Visibility};
use crate::web::dom::{Document, ElemData, NodeId, NodeKind};
use crate::web::layout::{BoxKind, LayoutBox};

const MAX_ACC_NAME_CHARS: usize = 512;
const MAX_UIA_DEPTH: usize = 128;
const MAX_UIA_NODES: usize = 16_384;
const MAX_ANCESTOR_WALK: usize = 32;
const FRAMEWORK_ID: &str = "Madify-Engine";

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiaRole {
    Document,
    Button,
    Hyperlink,
    Edit,
    CheckBox,
    RadioButton,
    ComboBox,
    Image,
    List,
    ListItem,
    Table,
    DataItem,
    Group,
    Pane,
    Text,
    Tab,
    TabItem,
}

impl UiaRole {
    #[allow(dead_code)]
    pub const fn control_type_id(self) -> i32 {
        match self {
            Self::Document => UIA_DocumentControlTypeId.0,
            Self::Button => UIA_ButtonControlTypeId.0,
            Self::Hyperlink => UIA_HyperlinkControlTypeId.0,
            Self::Edit => UIA_EditControlTypeId.0,
            Self::CheckBox => UIA_CheckBoxControlTypeId.0,
            Self::RadioButton => UIA_RadioButtonControlTypeId.0,
            Self::ComboBox => UIA_ComboBoxControlTypeId.0,
            Self::Image => UIA_ImageControlTypeId.0,
            Self::List => UIA_ListControlTypeId.0,
            Self::ListItem => UIA_ListItemControlTypeId.0,
            Self::Table => UIA_TableControlTypeId.0,
            Self::DataItem => UIA_DataItemControlTypeId.0,
            Self::Group => UIA_GroupControlTypeId.0,
            Self::Pane => UIA_PaneControlTypeId.0,
            Self::Text => UIA_TextControlTypeId.0,
            Self::Tab => UIA_TabControlTypeId.0,
            Self::TabItem => UIA_TabItemControlTypeId.0,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UiaNodeData {
    pub id: usize,
    pub dom_node: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub control_type_id: i32,
    pub aria_role: String,
    pub name: String,
    pub value: Option<String>,
    pub automation_id: String,
    pub bounds_client: (f64, f64, f64, f64),
    pub is_focusable: bool,
    pub is_focused: bool,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub heading_level: Option<u8>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UiaTreeSnapshot {
    pub title: String,
    pub url: String,
    pub viewport_w: f64,
    pub viewport_h: f64,
    pub nodes: Vec<UiaNodeData>,
    pub focused_uia_id: Option<usize>,
}

impl UiaTreeSnapshot {
    fn empty() -> Self {
        Self {
            title: String::new(),
            url: String::new(),
            viewport_w: 0.0,
            viewport_h: 0.0,
            nodes: vec![UiaNodeData {
                id: 0,
                dom_node: 0,
                parent: None,
                children: Vec::new(),
                control_type_id: UiaRole::Document.control_type_id(),
                aria_role: "document".to_string(),
                name: String::new(),
                value: None,
                automation_id: String::new(),
                bounds_client: (0.0, 0.0, 0.0, 0.0),
                is_focusable: true,
                is_focused: false,
                is_enabled: true,
                is_offscreen: false,
                heading_level: None,
            }],
            focused_uia_id: None,
        }
    }
}

#[derive(Clone, Debug)]
struct ElemSemantic {
    role: UiaRole,
    aria_role: String,
    heading_level: Option<u8>,
    name_from_content: bool,
    absorbs_plain_text: bool,
    is_link: bool,
    skip_if_empty_leaf: bool,
}

struct SnapshotBuilder<'a> {
    doc: &'a Document,
    viewport_w: f64,
    viewport_h: f64,
    focused_dom: Option<NodeId>,
    nodes: Vec<UiaNodeData>,
    focused_uia_id: Option<usize>,
}

impl<'a> SnapshotBuilder<'a> {
    fn push_node(&mut self, parent_id: usize, mut node: UiaNodeData) -> Option<usize> {
        if self.nodes.len() >= MAX_UIA_NODES || parent_id >= self.nodes.len() {
            return None;
        }
        let id = self.nodes.len();
        node.id = id;
        node.parent = Some(parent_id);
        if node.is_focused {
            self.focused_uia_id = Some(id);
        }
        self.nodes.push(node);
        self.nodes[parent_id].children.push(id);
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_box(
        &mut self,
        b: &LayoutBox,
        parent_uia_id: usize,
        scroll_x: f32,
        scroll_y: f32,
        enclosing_dom: Option<NodeId>,
        enclosing_link: Option<NodeId>,
        absorb_plain_text: bool,
        depth: usize,
    ) {
        if depth > MAX_UIA_DEPTH || self.nodes.len() >= MAX_UIA_NODES {
            return;
        }
        if b.style.display == Display::None || is_node_aria_hidden(self.doc, b.node) {
            return;
        }

        let (eff_sx, eff_sy) = if b.style.position == Position::Fixed {
            (0.0, 0.0)
        } else {
            (scroll_x, scroll_y)
        };
        let bounds = (
            (b.rect.x - eff_sx) as f64,
            (b.rect.y - eff_sy) as f64,
            b.rect.w.max(0.0) as f64,
            b.rect.h.max(0.0) as f64,
        );
        let visible = b.style.visibility == Visibility::Visible;
        let has_area = bounds.2 > 0.0 && bounds.3 > 0.0;
        let offscreen = compute_offscreen(bounds, self.viewport_w, self.viewport_h);
        let next_sx = eff_sx + b.scroll_x;
        let next_sy = eff_sy + b.scroll_y;

        match &b.kind {
            BoxKind::Input {
                value,
                password,
                focused,
                input_kind,
                ..
            } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(b.node);
                let (role, aria_role, heading_level) = resolve_override_or_default(
                    elem,
                    if *input_kind == 3 {
                        (UiaRole::Button, "button")
                    } else {
                        let is_search = elem
                            .and_then(|e| e.get_attr("type"))
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("search"));
                        (
                            UiaRole::Edit,
                            if is_search { "searchbox" } else { "textbox" },
                        )
                    },
                );
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let is_focused = self.focused_dom == Some(b.node) || *focused;
                let name = compute_acc_name(self.doc, b.node, false, None);
                let val = if *password { None } else { Some(value.clone()) };
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: val,
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused,
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Button { label } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(b.node);
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, (UiaRole::Button, "button"));
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let is_focused = self.focused_dom == Some(b.node);
                let name = compute_acc_name(self.doc, b.node, true, Some(label.as_str()));
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: aria_value_of(elem),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused,
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Checkbox { radio, .. } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(b.node);
                let default_role = if *radio {
                    (UiaRole::RadioButton, "radio")
                } else {
                    (UiaRole::CheckBox, "checkbox")
                };
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, default_role);
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let is_focused = self.focused_dom == Some(b.node);
                let name = compute_acc_name(self.doc, b.node, false, None);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: aria_value_of(elem),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused,
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Select { selected_label } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(b.node);
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, (UiaRole::ComboBox, "combobox"));
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let is_focused = self.focused_dom == Some(b.node);
                let name = compute_acc_name(self.doc, b.node, false, None);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: Some(selected_label.clone()),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused,
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Image {
                alt,
                link_href,
                link_node,
                ..
            } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                if let Some(a_id) = *link_node {
                    if enclosing_link != Some(a_id) {
                        self.emit_or_coalesce_inline_link(
                            parent_uia_id,
                            a_id,
                            link_href.as_deref(),
                            Some(alt.as_str()),
                            bounds,
                            offscreen,
                            enclosing_dom,
                        );
                        return;
                    }
                }
                let elem = self.doc.elem(b.node);
                if is_explicit_presentation(elem) {
                    return;
                }
                let name = compute_acc_name(self.doc, b.node, false, Some(alt.as_str()));
                let explicit_empty_alt = elem.and_then(|e| e.get_attr("alt")).is_some_and(|a| a.trim().is_empty());
                if explicit_empty_alt && name.is_empty() && elem.and_then(explicit_role_token).is_none() {
                    return;
                }
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, (UiaRole::Image, "img"));
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let is_focused = self.focused_dom == Some(b.node);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: aria_value_of(elem),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused,
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Svg {
                link_href,
                link_node,
                ..
            } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                if let Some(a_id) = *link_node {
                    if enclosing_link != Some(a_id) {
                        self.emit_or_coalesce_inline_link(
                            parent_uia_id,
                            a_id,
                            link_href.as_deref(),
                            None,
                            bounds,
                            offscreen,
                            enclosing_dom,
                        );
                        return;
                    }
                }
                let elem = self.doc.elem(b.node);
                if is_explicit_presentation(elem) {
                    return;
                }
                let name = compute_acc_name(self.doc, b.node, false, None);
                if name.is_empty() && elem.and_then(explicit_role_token).is_none() {
                    return;
                }
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, (UiaRole::Image, "img"));
                let enabled = !is_elem_disabled(self.doc, b.node);
                let focusable = is_elem_focusable(self.doc, b.node, enabled);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: b.node.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: aria_value_of(elem),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused: self.focused_dom == Some(b.node),
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Iframe { node: target } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, *target, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(*target);
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, (UiaRole::Pane, "document"));
                let enabled = !is_elem_disabled(self.doc, *target);
                let focusable = is_elem_focusable(self.doc, *target, enabled);
                let name = compute_acc_name(self.doc, *target, false, None);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: target.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: elem.and_then(|e| e.get_attr("src")).map(str::to_string),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused: self.focused_dom == Some(*target),
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Video { node: target, .. }
            | BoxKind::Audio { node: target, .. }
            | BoxKind::Canvas { node: target } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, *target, enclosing_dom)
                {
                    return;
                }
                let elem = self.doc.elem(*target);
                if is_explicit_presentation(elem) {
                    return;
                }
                let default_role = if matches!(b.kind, BoxKind::Canvas { .. }) {
                    (UiaRole::Image, "img")
                } else {
                    (UiaRole::Group, "group")
                };
                let name = compute_acc_name(self.doc, *target, false, None);
                if matches!(b.kind, BoxKind::Canvas { .. })
                    && name.is_empty()
                    && elem.and_then(explicit_role_token).is_none()
                {
                    return;
                }
                let (role, aria_role, heading_level) =
                    resolve_override_or_default(elem, default_role);
                let enabled = !is_elem_disabled(self.doc, *target);
                let focusable = is_elem_focusable(self.doc, *target, enabled);
                let node = UiaNodeData {
                    id: 0,
                    dom_node: target.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: role.control_type_id(),
                    aria_role,
                    name,
                    value: aria_value_of(elem),
                    automation_id: automation_id_of(elem),
                    bounds_client: bounds,
                    is_focusable: focusable,
                    is_focused: self.focused_dom == Some(*target),
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Hr => {
                if !visible || !has_area {
                    return;
                }
                let elem = self.doc.elem(b.node);
                if let Some(sem) = elem.and_then(|e| classify_explicit_role(e, false)) {
                    let enabled = !is_elem_disabled(self.doc, b.node);
                    let node = UiaNodeData {
                        id: 0,
                        dom_node: b.node.0,
                        parent: None,
                        children: Vec::new(),
                        control_type_id: sem.role.control_type_id(),
                        aria_role: sem.aria_role,
                        name: compute_acc_name(self.doc, b.node, false, None),
                        value: aria_value_of(elem),
                        automation_id: automation_id_of(elem),
                        bounds_client: bounds,
                        is_focusable: is_elem_focusable(self.doc, b.node, enabled),
                        is_focused: self.focused_dom == Some(b.node),
                        is_enabled: enabled,
                        is_offscreen: offscreen,
                        heading_level: sem.heading_level,
                    };
                    self.push_node(parent_uia_id, node);
                }
            }
            BoxKind::TextRun {
                text,
                link_href,
                link_node,
            } => {
                if !visible
                    || !has_area
                    || has_hidden_inline_ancestor(self.doc, b.node, enclosing_dom)
                {
                    return;
                }
                if let Some(a_id) = *link_node {
                    if enclosing_link != Some(a_id) {
                        self.emit_or_coalesce_inline_link(
                            parent_uia_id,
                            a_id,
                            link_href.as_deref(),
                            Some(text.as_str()),
                            bounds,
                            offscreen,
                            enclosing_dom,
                        );
                        return;
                    }
                }
                if let Some((inline_id, sem)) =
                    find_inline_role_ancestor(self.doc, b.node, enclosing_dom)
                {
                    self.emit_or_coalesce_inline_semantic(
                        parent_uia_id,
                        inline_id,
                        &sem,
                        Some(text.as_str()),
                        bounds,
                        offscreen,
                    );
                    return;
                }
                if absorb_plain_text {
                    return;
                }
                let cleaned = normalize_acc_text(text);
                if cleaned.is_empty() {
                    return;
                }
                let owner_id = find_inline_text_owner(self.doc, b.node, enclosing_dom);
                if let Some(&last_id) = self.nodes[parent_uia_id].children.last() {
                    let last = &mut self.nodes[last_id];
                    if last.control_type_id == UiaRole::Text.control_type_id()
                        && last.aria_role == "text"
                        && last.dom_node == owner_id.0
                    {
                        last.bounds_client = union_bounds(last.bounds_client, bounds);
                        last.is_offscreen = last.is_offscreen && offscreen;
                        if self.doc.elem(owner_id).and_then(|e| e.get_attr("aria-label")).is_none() {
                            append_acc_text(&mut last.name, &cleaned);
                        }
                        return;
                    }
                }
                let owner_elem = self.doc.elem(owner_id);
                let enabled = !is_elem_disabled(self.doc, owner_id);
                let name = if owner_elem.is_some() {
                    compute_acc_name(self.doc, owner_id, false, Some(&cleaned))
                } else {
                    truncate_chars(&cleaned, MAX_ACC_NAME_CHARS)
                };
                if name.is_empty() {
                    return;
                }
                let node = UiaNodeData {
                    id: 0,
                    dom_node: owner_id.0,
                    parent: None,
                    children: Vec::new(),
                    control_type_id: UiaRole::Text.control_type_id(),
                    aria_role: "text".to_string(),
                    name,
                    value: None,
                    automation_id: automation_id_of(owner_elem),
                    bounds_client: bounds,
                    is_focusable: is_elem_focusable(self.doc, owner_id, enabled),
                    is_focused: self.focused_dom == Some(owner_id),
                    is_enabled: enabled,
                    is_offscreen: offscreen,
                    heading_level: None,
                };
                self.push_node(parent_uia_id, node);
            }
            BoxKind::Container => {
                self.walk_container_box(
                    b,
                    parent_uia_id,
                    bounds,
                    visible,
                    has_area,
                    offscreen,
                    next_sx,
                    next_sy,
                    enclosing_link,
                    absorb_plain_text,
                    depth,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_container_box(
        &mut self,
        b: &LayoutBox,
        parent_uia_id: usize,
        bounds: (f64, f64, f64, f64),
        visible: bool,
        has_area: bool,
        offscreen: bool,
        next_sx: f32,
        next_sy: f32,
        enclosing_link: Option<NodeId>,
        parent_absorb_text: bool,
        depth: usize,
    ) {
        let Some(elem) = self.doc.elem(b.node) else {
            for child in &b.children {
                self.walk_box(
                    child,
                    parent_uia_id,
                    next_sx,
                    next_sy,
                    Some(b.node),
                    enclosing_link,
                    parent_absorb_text,
                    depth + 1,
                );
            }
            return;
        };

        if matches!(elem.tag.as_str(), "html" | "body") && explicit_role_token(elem).is_none() {
            if elem.tag == "body" && self.focused_dom == Some(b.node) && self.focused_uia_id.is_none() {
                self.nodes[0].is_focused = true;
                self.focused_uia_id = Some(0);
            }
            for child in &b.children {
                self.walk_box(
                    child,
                    parent_uia_id,
                    next_sx,
                    next_sy,
                    Some(b.node),
                    enclosing_link,
                    false,
                    depth + 1,
                );
            }
            return;
        }

        let enabled = !is_elem_disabled(self.doc, b.node);
        let focusable = is_elem_focusable(self.doc, b.node, enabled);
        let only_plain_text = box_has_only_plain_text(self.doc, b);
        let semantic = classify_container_element(elem, focusable, only_plain_text);

        let Some(sem) = semantic else {
            for child in &b.children {
                self.walk_box(
                    child,
                    parent_uia_id,
                    next_sx,
                    next_sy,
                    Some(b.node),
                    enclosing_link,
                    parent_absorb_text,
                    depth + 1,
                );
            }
            return;
        };

        let name = compute_acc_name(self.doc, b.node, sem.name_from_content, None);
        let value = if sem.is_link {
            elem.get_attr("href").map(str::to_string)
        } else {
            aria_value_of(Some(elem))
        };
        let is_focused = self.focused_dom == Some(b.node);
        let saved_len = self.nodes.len();
        let prev_focus = self.focused_uia_id;

        let node = UiaNodeData {
            id: 0,
            dom_node: b.node.0,
            parent: None,
            children: Vec::new(),
            control_type_id: sem.role.control_type_id(),
            aria_role: sem.aria_role,
            name,
            value,
            automation_id: automation_id_of(Some(elem)),
            bounds_client: bounds,
            is_focusable: focusable,
            is_focused,
            is_enabled: enabled,
            is_offscreen: offscreen,
            heading_level: sem.heading_level,
        };
        let Some(uia_id) = self.push_node(parent_uia_id, node) else {
            return;
        };

        let child_link = if sem.is_link {
            Some(b.node)
        } else {
            enclosing_link
        };
        for child in &b.children {
            self.walk_box(
                child,
                uia_id,
                next_sx,
                next_sy,
                Some(b.node),
                child_link,
                sem.absorbs_plain_text,
                depth + 1,
            );
        }

        let no_children = self.nodes[uia_id].children.is_empty();
        let should_prune_empty = no_children
            && ((!visible || !has_area)
                || (sem.skip_if_empty_leaf && self.nodes[uia_id].name.is_empty()));

        if should_prune_empty && self.nodes.len() == saved_len + 1 {
            self.nodes.pop();
            self.nodes[parent_uia_id].children.pop();
            if self.focused_uia_id == Some(uia_id) {
                self.focused_uia_id = prev_focus;
            }
        } else if !no_children && !has_area {
            if let Some(combined) = children_union_bounds(&self.nodes, uia_id) {
                self.nodes[uia_id].bounds_client = combined;
                self.nodes[uia_id].is_offscreen =
                    compute_offscreen(combined, self.viewport_w, self.viewport_h);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_or_coalesce_inline_link(
        &mut self,
        parent_uia_id: usize,
        a_id: NodeId,
        link_href: Option<&str>,
        fallback_text: Option<&str>,
        bounds: (f64, f64, f64, f64),
        offscreen: bool,
        enclosing_dom: Option<NodeId>,
    ) {
        if is_node_aria_hidden(self.doc, a_id)
            || has_hidden_inline_ancestor(self.doc, a_id, enclosing_dom)
        {
            return;
        }
        if let Some(&last_id) = self.nodes[parent_uia_id].children.last() {
            let last = &mut self.nodes[last_id];
            if last.dom_node == a_id.0 {
                last.bounds_client = union_bounds(last.bounds_client, bounds);
                last.is_offscreen = last.is_offscreen && offscreen;
                return;
            }
        }
        let elem = self.doc.elem(a_id);
        let (role, aria_role, heading_level) =
            resolve_override_or_default(elem, (UiaRole::Hyperlink, "link"));
        let enabled = !is_elem_disabled(self.doc, a_id);
        let focusable = is_elem_focusable(self.doc, a_id, enabled);
        let name = compute_acc_name(self.doc, a_id, true, fallback_text);
        let value = link_href
            .map(str::to_string)
            .or_else(|| elem.and_then(|e| e.get_attr("href")).map(str::to_string));
        let node = UiaNodeData {
            id: 0,
            dom_node: a_id.0,
            parent: None,
            children: Vec::new(),
            control_type_id: role.control_type_id(),
            aria_role,
            name,
            value,
            automation_id: automation_id_of(elem),
            bounds_client: bounds,
            is_focusable: focusable,
            is_focused: self.focused_dom == Some(a_id),
            is_enabled: enabled,
            is_offscreen: offscreen,
            heading_level,
        };
        self.push_node(parent_uia_id, node);
    }

    fn emit_or_coalesce_inline_semantic(
        &mut self,
        parent_uia_id: usize,
        elem_id: NodeId,
        sem: &ElemSemantic,
        fallback_text: Option<&str>,
        bounds: (f64, f64, f64, f64),
        offscreen: bool,
    ) {
        if let Some(&last_id) = self.nodes[parent_uia_id].children.last() {
            let last = &mut self.nodes[last_id];
            if last.dom_node == elem_id.0 {
                last.bounds_client = union_bounds(last.bounds_client, bounds);
                last.is_offscreen = last.is_offscreen && offscreen;
                return;
            }
        }
        let elem = self.doc.elem(elem_id);
        let enabled = !is_elem_disabled(self.doc, elem_id);
        let focusable = is_elem_focusable(self.doc, elem_id, enabled);
        let name = compute_acc_name(self.doc, elem_id, sem.name_from_content, fallback_text);
        let value = if sem.is_link {
            elem.and_then(|e| e.get_attr("href")).map(str::to_string)
        } else {
            aria_value_of(elem)
        };
        let node = UiaNodeData {
            id: 0,
            dom_node: elem_id.0,
            parent: None,
            children: Vec::new(),
            control_type_id: sem.role.control_type_id(),
            aria_role: sem.aria_role.clone(),
            name,
            value,
            automation_id: automation_id_of(elem),
            bounds_client: bounds,
            is_focusable: focusable,
            is_focused: self.focused_dom == Some(elem_id),
            is_enabled: enabled,
            is_offscreen: offscreen,
            heading_level: sem.heading_level,
        };
        self.push_node(parent_uia_id, node);
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn build_uia_snapshot(
    doc: &Document,
    root_box: &LayoutBox,
    title: &str,
    url: &str,
    scroll_x: f32,
    scroll_y: f32,
    viewport_w: f32,
    viewport_h: f32,
    focused_dom: Option<NodeId>,
) -> UiaTreeSnapshot {
    let vp_w = viewport_w.max(0.0) as f64;
    let vp_h = viewport_h.max(0.0) as f64;
    let doc_name = {
        let t = normalize_acc_text(title);
        if !t.is_empty() {
            truncate_chars(&t, MAX_ACC_NAME_CHARS)
        } else {
            truncate_chars(&normalize_acc_text(url), MAX_ACC_NAME_CHARS)
        }
    };
    let root_focused = focused_dom == Some(doc.root);
    let root_node = UiaNodeData {
        id: 0,
        dom_node: doc.root.0,
        parent: None,
        children: Vec::new(),
        control_type_id: UiaRole::Document.control_type_id(),
        aria_role: "document".to_string(),
        name: doc_name,
        value: (!url.is_empty()).then(|| url.to_string()),
        automation_id: String::new(),
        bounds_client: (0.0, 0.0, vp_w, vp_h),
        is_focusable: true,
        is_focused: root_focused,
        is_enabled: true,
        is_offscreen: false,
        heading_level: None,
    };

    let mut builder = SnapshotBuilder {
        doc,
        viewport_w: vp_w,
        viewport_h: vp_h,
        focused_dom,
        nodes: vec![root_node],
        focused_uia_id: root_focused.then_some(0),
    };

    builder.walk_box(root_box, 0, scroll_x, scroll_y, None, None, false, 0);

    if builder.focused_uia_id.is_some_and(|id| id != 0) {
        builder.nodes[0].is_focused = false;
    }

    UiaTreeSnapshot {
        title: title.to_string(),
        url: url.to_string(),
        viewport_w: vp_w,
        viewport_h: vp_h,
        nodes: builder.nodes,
        focused_uia_id: builder.focused_uia_id,
    }
}

fn explicit_role_token(elem: &ElemData) -> Option<&str> {
    let raw = elem.get_attr("role")?;
    raw.split_whitespace().find(|tok| !tok.is_empty())
}

fn is_explicit_presentation(elem: Option<&ElemData>) -> bool {
    elem.and_then(explicit_role_token)
        .is_some_and(|r| r.eq_ignore_ascii_case("none") || r.eq_ignore_ascii_case("presentation"))
}

fn parse_aria_heading_level(elem: &ElemData) -> u8 {
    elem.get_attr("aria-level")
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map(|v| v.clamp(1, 6))
        .unwrap_or(2)
}

fn classify_explicit_role(elem: &ElemData, only_plain_text: bool) -> Option<ElemSemantic> {
    let role_tok = explicit_role_token(elem)?.to_ascii_lowercase();
    let (role, name_from_content, absorbs_plain_text, is_link, heading_level) =
        match role_tok.as_str() {
            "none" | "presentation" => return None,
            "document" | "application" => (UiaRole::Document, false, false, false, None),
            "button" | "switch" => (UiaRole::Button, true, true, false, None),
            "link" => (UiaRole::Hyperlink, true, true, true, None),
            "textbox" | "searchbox" | "spinbutton" => (UiaRole::Edit, false, false, false, None),
            "checkbox" | "menuitemcheckbox" => (UiaRole::CheckBox, true, only_plain_text, false, None),
            "radio" | "menuitemradio" => (UiaRole::RadioButton, true, only_plain_text, false, None),
            "combobox" | "listbox" => (UiaRole::ComboBox, false, false, false, None),
            "img" | "figure" => (UiaRole::Image, false, false, false, None),
            "list" | "menu" | "menubar" | "tree" => (UiaRole::List, false, false, false, None),
            "listitem" | "menuitem" | "option" | "treeitem" => {
                (UiaRole::ListItem, only_plain_text, only_plain_text, false, None)
            }
            "table" | "grid" | "treegrid" => (UiaRole::Table, false, false, false, None),
            "row" | "cell" | "gridcell" | "columnheader" | "rowheader" => {
                (UiaRole::DataItem, only_plain_text, only_plain_text, false, None)
            }
            "tablist" => (UiaRole::Tab, false, false, false, None),
            "tab" => (UiaRole::TabItem, true, only_plain_text, false, None),
            "heading" => (
                UiaRole::Text,
                true,
                true,
                false,
                Some(parse_aria_heading_level(elem)),
            ),
            "text" | "paragraph" => (UiaRole::Text, true, true, false, None),
            "pane" | "tabpanel" | "region" => (UiaRole::Pane, false, false, false, None),
            "navigation" | "main" | "banner" | "contentinfo" | "article" | "complementary"
            | "form" | "search" | "group" | "radiogroup" | "toolbar" | "dialog"
            | "alertdialog" | "alert" | "status" | "separator" => {
                (UiaRole::Group, false, false, false, None)
            }
            _ => return None,
        };
    Some(ElemSemantic {
        role,
        aria_role: role_tok,
        heading_level,
        name_from_content,
        absorbs_plain_text,
        is_link,
        skip_if_empty_leaf: false,
    })
}

fn resolve_override_or_default(
    elem: Option<&ElemData>,
    default: (UiaRole, &str),
) -> (UiaRole, String, Option<u8>) {
    if let Some(sem) = elem.and_then(|e| classify_explicit_role(e, true)) {
        (sem.role, sem.aria_role, sem.heading_level)
    } else {
        (default.0, default.1.to_string(), None)
    }
}

fn classify_container_element(
    elem: &ElemData,
    focusable: bool,
    only_plain_text: bool,
) -> Option<ElemSemantic> {
    if explicit_role_token(elem).is_some() {
        if let Some(sem) = classify_explicit_role(elem, only_plain_text) {
            return Some(sem);
        }
        if !focusable {
            return None;
        }
    }

    match elem.tag.as_str() {
        "a" if elem.get_attr("href").is_some() => Some(ElemSemantic {
            role: UiaRole::Hyperlink,
            aria_role: "link".to_string(),
            heading_level: None,
            name_from_content: true,
            absorbs_plain_text: true,
            is_link: true,
            skip_if_empty_leaf: false,
        }),
        "button" => Some(ElemSemantic {
            role: UiaRole::Button,
            aria_role: "button".to_string(),
            heading_level: None,
            name_from_content: true,
            absorbs_plain_text: true,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = elem.tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            Some(ElemSemantic {
                role: UiaRole::Text,
                aria_role: "heading".to_string(),
                heading_level: Some(level),
                name_from_content: true,
                absorbs_plain_text: true,
                is_link: false,
                skip_if_empty_leaf: true,
            })
        }
        "nav" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "navigation".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "main" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "main".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "header" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "banner".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "footer" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "contentinfo".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "article" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "article".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "section" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "region".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "aside" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "complementary".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "form" => Some(ElemSemantic {
            role: UiaRole::Group,
            aria_role: "form".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "ul" | "ol" => Some(ElemSemantic {
            role: UiaRole::List,
            aria_role: "list".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "li" => Some(ElemSemantic {
            role: UiaRole::ListItem,
            aria_role: "listitem".to_string(),
            heading_level: None,
            name_from_content: only_plain_text,
            absorbs_plain_text: only_plain_text,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "table" => Some(ElemSemantic {
            role: UiaRole::Table,
            aria_role: "table".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "tr" => Some(ElemSemantic {
            role: UiaRole::DataItem,
            aria_role: "row".to_string(),
            heading_level: None,
            name_from_content: false,
            absorbs_plain_text: false,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "td" => Some(ElemSemantic {
            role: UiaRole::DataItem,
            aria_role: "cell".to_string(),
            heading_level: None,
            name_from_content: only_plain_text,
            absorbs_plain_text: only_plain_text,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "th" => Some(ElemSemantic {
            role: UiaRole::DataItem,
            aria_role: "columnheader".to_string(),
            heading_level: None,
            name_from_content: only_plain_text,
            absorbs_plain_text: only_plain_text,
            is_link: false,
            skip_if_empty_leaf: false,
        }),
        "p" | "span" | "label" => Some(ElemSemantic {
            role: UiaRole::Text,
            aria_role: "text".to_string(),
            heading_level: None,
            name_from_content: true,
            absorbs_plain_text: only_plain_text,
            is_link: false,
            skip_if_empty_leaf: true,
        }),
        _ => {
            let has_label = elem
                .get_attr("aria-label")
                .is_some_and(|v| !v.trim().is_empty());
            if focusable || has_label {
                Some(ElemSemantic {
                    role: UiaRole::Pane,
                    aria_role: "group".to_string(),
                    heading_level: None,
                    name_from_content: false,
                    absorbs_plain_text: false,
                    is_link: false,
                    skip_if_empty_leaf: false,
                })
            } else {
                None
            }
        }
    }
}

fn box_has_only_plain_text(doc: &Document, b: &LayoutBox) -> bool {
    if b.children.is_empty() {
        return true;
    }
    b.children.iter().all(|c| match &c.kind {
        BoxKind::TextRun { link_node: None, .. } => {
            find_inline_role_ancestor(doc, c.node, Some(b.node)).is_none()
        }
        _ => false,
    })
}

fn find_inline_role_ancestor(
    doc: &Document,
    start: NodeId,
    stop_at: Option<NodeId>,
) -> Option<(NodeId, ElemSemantic)> {
    let mut cur = doc.nodes.get(start.0)?.parent;
    let mut hops = 0usize;
    while let Some(id) = cur {
        if Some(id) == stop_at || hops >= MAX_ANCESTOR_WALK {
            break;
        }
        hops += 1;
        if let Some(e) = doc.elem(id) {
            if let Some(sem) = classify_explicit_role(e, true) {
                return Some((id, sem));
            }
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

fn find_inline_text_owner(doc: &Document, text_node: NodeId, stop_at: Option<NodeId>) -> NodeId {
    if let Some(parent_id) = doc.nodes.get(text_node.0).and_then(|n| n.parent) {
        if Some(parent_id) != stop_at {
            if let Some(e) = doc.elem(parent_id) {
                if matches!(e.tag.as_str(), "span" | "label") {
                    return parent_id;
                }
            }
        }
    }
    text_node
}

fn is_node_aria_hidden(doc: &Document, id: NodeId) -> bool {
    let Some(e) = doc.elem(id) else {
        return false;
    };
    e.get_attr("aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        || e.get_attr("hidden").is_some()
        || e.get_attr("inert").is_some()
}

fn has_hidden_inline_ancestor(doc: &Document, start: NodeId, stop_at: Option<NodeId>) -> bool {
    let mut cur = doc.nodes.get(start.0).and_then(|n| n.parent);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if Some(id) == stop_at || hops >= MAX_ANCESTOR_WALK {
            break;
        }
        hops += 1;
        if is_node_aria_hidden(doc, id) {
            return true;
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

fn is_elem_disabled(doc: &Document, id: NodeId) -> bool {
    if let Some(e) = doc.elem(id) {
        if e.get_attr("disabled").is_some()
            || e.get_attr("aria-disabled")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            return true;
        }
    }
    let mut cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    let mut hops = 0usize;
    while let Some(pid) = cur {
        if hops >= MAX_ANCESTOR_WALK {
            break;
        }
        hops += 1;
        if let Some(pe) = doc.elem(pid) {
            if pe.tag == "fieldset" && pe.get_attr("disabled").is_some() {
                return true;
            }
        }
        cur = doc.nodes.get(pid.0).and_then(|n| n.parent);
    }
    false
}

fn is_elem_focusable(doc: &Document, id: NodeId, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    let Some(e) = doc.elem(id) else {
        return false;
    };
    if let Some(ti) = e
        .get_attr("tabindex")
        .and_then(|s| s.trim().parse::<i32>().ok())
    {
        return ti >= 0;
    }
    if e.get_attr("contenteditable")
        .is_some_and(|v| v.is_empty() || v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    match e.tag.as_str() {
        "a" | "area" => e.get_attr("href").is_some(),
        "button" | "textarea" | "select" | "summary" => true,
        "input" => !e
            .get_attr("type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")),
        _ => false,
    }
}

fn automation_id_of(elem: Option<&ElemData>) -> String {
    elem.and_then(|e| e.id()).unwrap_or("").to_string()
}

fn aria_value_of(elem: Option<&ElemData>) -> Option<String> {
    let e = elem?;
    e.get_attr("aria-valuetext")
        .or_else(|| e.get_attr("aria-valuenow"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn compute_acc_name(
    doc: &Document,
    id: NodeId,
    allow_text_content: bool,
    fallback_text: Option<&str>,
) -> String {
    if let Some(e) = doc.elem(id) {
        if let Some(s) = attr_acc_text(e, "aria-label") {
            return s;
        }
        if let Some(s) = attr_acc_text(e, "alt") {
            return s;
        }
        if let Some(s) = attr_acc_text(e, "title") {
            return s;
        }
        if let Some(s) = attr_acc_text(e, "placeholder") {
            return s;
        }
        if matches!(e.tag.as_str(), "input" | "button") {
            let input_type = e.get_attr("type").unwrap_or("text").trim();
            let is_password = e.tag == "input" && input_type.eq_ignore_ascii_case("password");
            if !is_password {
                let raw_val = if !e.value.is_empty() {
                    Some(e.value.as_str())
                } else {
                    e.get_attr("value")
                };
                if let Some(v) = raw_val {
                    let norm = normalize_acc_text(v);
                    if !norm.is_empty() {
                        return truncate_chars(&norm, MAX_ACC_NAME_CHARS);
                    }
                }
            }
        }
        if allow_text_content {
            let text = collect_accessible_text(doc, id);
            if !text.is_empty() {
                return text;
            }
        }
        if matches!(e.tag.as_str(), "input" | "textarea" | "select") {
            if let Some(label_text) = find_associated_label_text(doc, id, e) {
                return label_text;
            }
        }
    }
    if let Some(fb) = fallback_text {
        let norm = normalize_acc_text(fb);
        if !norm.is_empty() {
            return truncate_chars(&norm, MAX_ACC_NAME_CHARS);
        }
    }
    String::new()
}

fn attr_acc_text(elem: &ElemData, attr: &str) -> Option<String> {
    let v = elem.get_attr(attr)?;
    let norm = normalize_acc_text(v);
    if norm.is_empty() {
        None
    } else {
        Some(truncate_chars(&norm, MAX_ACC_NAME_CHARS))
    }
}

fn collect_accessible_text(doc: &Document, root: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        if visited >= 2048 || out.chars().count() >= MAX_ACC_NAME_CHARS {
            break;
        }
        visited += 1;
        let Some(node) = doc.nodes.get(cur.0) else {
            continue;
        };
        match &node.kind {
            NodeKind::Text(t) => {
                let norm = normalize_acc_text(t);
                if !norm.is_empty() {
                    append_acc_text(&mut out, &norm);
                }
            }
            NodeKind::Element(e) => {
                if cur != root
                    && (is_node_aria_hidden(doc, cur)
                        || matches!(
                            e.tag.as_str(),
                            "script" | "style" | "noscript" | "template"
                        ))
                {
                    continue;
                }
                if e.tag == "img" {
                    if let Some(alt) = attr_acc_text(e, "alt") {
                        append_acc_text(&mut out, &alt);
                    }
                    continue;
                }
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
            NodeKind::Comment(_) => {}
            _ => {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
    truncate_chars(&out, MAX_ACC_NAME_CHARS)
}

fn find_associated_label_text(doc: &Document, id: NodeId, elem: &ElemData) -> Option<String> {
    if let Some(elem_id) = elem.id() {
        for (idx, node) in doc.nodes.iter().enumerate() {
            if let NodeKind::Element(le) = &node.kind {
                if le.tag == "label"
                    && le
                        .get_attr("for")
                        .is_some_and(|f| f.trim() == elem_id)
                {
                    let text = collect_accessible_text(doc, NodeId(idx));
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
        }
    }
    let mut cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    let mut hops = 0usize;
    while let Some(pid) = cur {
        if hops >= MAX_ANCESTOR_WALK {
            break;
        }
        hops += 1;
        if let Some(pe) = doc.elem(pid) {
            if pe.tag == "label" {
                let text = collect_accessible_text(doc, pid);
                if !text.is_empty() {
                    return Some(text);
                }
                break;
            }
        }
        cur = doc.nodes.get(pid.0).and_then(|n| n.parent);
    }
    None
}

fn normalize_acc_text(s: &str) -> String {
    let mut out = String::new();
    for part in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
        if out.chars().count() >= MAX_ACC_NAME_CHARS {
            break;
        }
    }
    truncate_chars(&out, MAX_ACC_NAME_CHARS)
}

fn append_acc_text(dst: &mut String, part: &str) {
    if part.is_empty() || dst.chars().count() >= MAX_ACC_NAME_CHARS {
        return;
    }
    if !dst.is_empty() {
        dst.push(' ');
    }
    dst.push_str(part);
    if dst.chars().count() > MAX_ACC_NAME_CHARS {
        *dst = truncate_chars(dst, MAX_ACC_NAME_CHARS);
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s[..byte_idx].to_string(),
        None => s.to_string(),
    }
}

fn compute_offscreen(bounds: (f64, f64, f64, f64), vp_w: f64, vp_h: f64) -> bool {
    let (x, y, w, h) = bounds;
    if w <= 0.0 || h <= 0.0 {
        return true;
    }
    if vp_w > 0.0 && vp_h > 0.0 {
        x + w <= 0.0 || y + h <= 0.0 || x >= vp_w || y >= vp_h
    } else {
        false
    }
}

fn union_bounds(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    if a.2 <= 0.0 || a.3 <= 0.0 {
        return b;
    }
    if b.2 <= 0.0 || b.3 <= 0.0 {
        return a;
    }
    let min_x = a.0.min(b.0);
    let min_y = a.1.min(b.1);
    let max_x = (a.0 + a.2).max(b.0 + b.2);
    let max_y = (a.1 + a.3).max(b.1 + b.3);
    (min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
}

fn children_union_bounds(nodes: &[UiaNodeData], parent_id: usize) -> Option<(f64, f64, f64, f64)> {
    let mut acc: Option<(f64, f64, f64, f64)> = None;
    for &cid in &nodes[parent_id].children {
        let cb = nodes[cid].bounds_client;
        if cb.2 > 0.0 && cb.3 > 0.0 {
            acc = Some(match acc {
                Some(cur) => union_bounds(cur, cb),
                None => cb,
            });
        }
    }
    acc
}

fn rect_contains(bounds: (f64, f64, f64, f64), px: f64, py: f64) -> bool {
    let (x, y, w, h) = bounds;
    w > 0.0 && h > 0.0 && px >= x && px < x + w && py >= y && py < y + h
}

static UIA_ACTIVE: AtomicBool = AtomicBool::new(false);

#[allow(dead_code)]
pub fn mark_uia_active() {
    UIA_ACTIVE.store(true, Ordering::Release);
}

#[allow(dead_code)]
pub fn is_uia_active() -> bool {
    UIA_ACTIVE.load(Ordering::Acquire)
}

fn snapshot_registry() -> &'static RwLock<HashMap<isize, Arc<UiaTreeSnapshot>>> {
    static REGISTRY: OnceLock<RwLock<HashMap<isize, Arc<UiaTreeSnapshot>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

#[allow(dead_code)]
pub fn update_uia_snapshot(hwnd_key: isize, snapshot: UiaTreeSnapshot) {
    let mut guard = snapshot_registry()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(hwnd_key, Arc::new(snapshot));
}

#[allow(dead_code)]
pub fn remove_uia_snapshot(hwnd_key: isize) {
    let mut guard = snapshot_registry()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    guard.remove(&hwnd_key);
}

#[allow(dead_code)]
pub fn get_uia_snapshot(hwnd_key: isize) -> Option<Arc<UiaTreeSnapshot>> {
    let guard = snapshot_registry()
        .read()
        .unwrap_or_else(|e| e.into_inner());
    guard.get(&hwnd_key).cloned()
}

fn localized_control_type_for_node(node: &UiaNodeData) -> &'static str {
    if node.heading_level.is_some() {
        return "heading";
    }
    match node.control_type_id {
        x if x == UIA_DocumentControlTypeId.0 => "document",
        x if x == UIA_ButtonControlTypeId.0 => "button",
        x if x == UIA_HyperlinkControlTypeId.0 => "link",
        x if x == UIA_EditControlTypeId.0 => "edit",
        x if x == UIA_CheckBoxControlTypeId.0 => "check box",
        x if x == UIA_RadioButtonControlTypeId.0 => "radio button",
        x if x == UIA_ComboBoxControlTypeId.0 => "combo box",
        x if x == UIA_ImageControlTypeId.0 => "image",
        x if x == UIA_ListControlTypeId.0 => "list",
        x if x == UIA_ListItemControlTypeId.0 => "list item",
        x if x == UIA_TableControlTypeId.0 => "table",
        x if x == UIA_DataItemControlTypeId.0 => "data item",
        x if x == UIA_GroupControlTypeId.0 => "group",
        x if x == UIA_PaneControlTypeId.0 => "pane",
        x if x == UIA_TextControlTypeId.0 => "text",
        x if x == UIA_TabControlTypeId.0 => "tab",
        x if x == UIA_TabItemControlTypeId.0 => "tab item",
        _ => "custom",
    }
}

fn node_property_value(
    snapshot: &UiaTreeSnapshot,
    node_id: usize,
    propertyid: UIA_PROPERTY_ID,
) -> VARIANT {
    let Some(node) = snapshot.nodes.get(node_id) else {
        return VARIANT::default();
    };
    #[allow(non_upper_case_globals)]
    match propertyid {
        UIA_NamePropertyId => VARIANT::from(node.name.as_str()),
        UIA_ControlTypePropertyId => VARIANT::from(node.control_type_id),
        UIA_IsContentElementPropertyId => VARIANT::from(true),
        UIA_IsControlElementPropertyId => VARIANT::from(true),
        UIA_IsKeyboardFocusablePropertyId => VARIANT::from(node.is_focusable),
        UIA_HasKeyboardFocusPropertyId => VARIANT::from(node.is_focused),
        UIA_IsEnabledPropertyId => VARIANT::from(node.is_enabled),
        UIA_IsOffscreenPropertyId => VARIANT::from(node.is_offscreen),
        UIA_AriaRolePropertyId => VARIANT::from(node.aria_role.as_str()),
        UIA_AutomationIdPropertyId => {
            if node.automation_id.is_empty() {
                VARIANT::default()
            } else {
                VARIANT::from(node.automation_id.as_str())
            }
        }
        UIA_ValueValuePropertyId => match node.value.as_deref() {
            Some(v) => VARIANT::from(v),
            None => VARIANT::default(),
        },
        UIA_FrameworkIdPropertyId => VARIANT::from(FRAMEWORK_ID),
        UIA_LocalizedControlTypePropertyId => VARIANT::from(localized_control_type_for_node(node)),
        UIA_HeadingLevelPropertyId => match node.heading_level {
            Some(lvl) => VARIANT::from(HeadingLevel_None.0 + lvl.clamp(1, 6) as i32),
            None => VARIANT::from(HeadingLevel_None.0),
        },
        _ => VARIANT::default(),
    }
}

fn build_runtime_id(node_id: usize) -> windows_core::Result<*mut SAFEARRAY> {
    let ids = [UiaAppendRuntimeId as i32, node_id as i32];
    unsafe {
        let psa = SafeArrayCreateVector(VT_I4, 0, ids.len() as u32);
        if psa.is_null() {
            return Err(Error::from_hresult(E_OUTOFMEMORY));
        }
        for (i, val) in ids.iter().enumerate() {
            let idx = i as i32;
            if let Err(err) = SafeArrayPutElement(psa, &idx, (val as *const i32).cast::<c_void>()) {
                let _ = SafeArrayDestroy(psa);
                return Err(err);
            }
        }
        Ok(psa)
    }
}

fn node_bounding_rect(hwnd: HWND, snapshot: &UiaTreeSnapshot, node_id: usize) -> UiaRect {
    let (x, y, w, h) = snapshot
        .nodes
        .get(node_id)
        .map(|n| n.bounds_client)
        .unwrap_or((0.0, 0.0, 0.0, 0.0));
    if !hwnd.is_invalid() {
        let mut pt = POINT {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        if unsafe { ClientToScreen(hwnd, &mut pt) }.as_bool() {
            return UiaRect {
                left: pt.x as f64,
                top: pt.y as f64,
                width: w.max(0.0),
                height: h.max(0.0),
            };
        }
    }
    UiaRect {
        left: x,
        top: y,
        width: w.max(0.0),
        height: h.max(0.0),
    }
}

fn make_fragment(
    hwnd: HWND,
    snapshot: &Arc<UiaTreeSnapshot>,
    node_id: usize,
) -> IRawElementProviderFragment {
    if node_id == 0 {
        UiaRootProvider::new(hwnd, Arc::clone(snapshot)).into()
    } else {
        UiaNodeProvider::new(hwnd, Arc::clone(snapshot), node_id).into()
    }
}

fn navigate_node(
    hwnd: HWND,
    snapshot: &Arc<UiaTreeSnapshot>,
    node_id: usize,
    direction: NavigateDirection,
) -> windows_core::Result<IRawElementProviderFragment> {
    let node = snapshot.nodes.get(node_id).ok_or_else(Error::empty)?;
    #[allow(non_upper_case_globals)]
    let target = match direction {
        NavigateDirection_Parent => {
            if node_id == 0 {
                None
            } else {
                node.parent
            }
        }
        NavigateDirection_FirstChild => node.children.first().copied(),
        NavigateDirection_LastChild => node.children.last().copied(),
        NavigateDirection_NextSibling => {
            if node_id == 0 {
                None
            } else {
                let parent_id = node.parent.ok_or_else(Error::empty)?;
                let siblings = &snapshot.nodes[parent_id].children;
                siblings
                    .iter()
                    .position(|&c| c == node_id)
                    .and_then(|pos| siblings.get(pos + 1).copied())
            }
        }
        NavigateDirection_PreviousSibling => {
            if node_id == 0 {
                None
            } else {
                let parent_id = node.parent.ok_or_else(Error::empty)?;
                let siblings = &snapshot.nodes[parent_id].children;
                siblings
                    .iter()
                    .position(|&c| c == node_id)
                    .and_then(|pos| pos.checked_sub(1).and_then(|p| siblings.get(p).copied()))
            }
        }
        _ => None,
    };
    match target {
        Some(target_id) if target_id < snapshot.nodes.len() => {
            Ok(make_fragment(hwnd, snapshot, target_id))
        }
        // Returning Error::empty() produces S_OK with a null out-pointer per UIA COM contract.
        _ => Err(Error::empty()),
    }
}

fn hit_test_subtree(snapshot: &UiaTreeSnapshot, node_id: usize, cx: f64, cy: f64) -> Option<usize> {
    let node = snapshot.nodes.get(node_id)?;
    for &child_id in node.children.iter().rev() {
        if let Some(hit) = hit_test_subtree(snapshot, child_id, cx, cy) {
            return Some(hit);
        }
    }
    if node_id == 0 {
        return None;
    }
    if !node.is_offscreen && rect_contains(node.bounds_client, cx, cy) {
        Some(node_id)
    } else {
        None
    }
}

#[allow(dead_code)]
#[windows_core::implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
pub struct UiaRootProvider {
    hwnd: HWND,
    snapshot: Arc<UiaTreeSnapshot>,
}

impl UiaRootProvider {
    #[allow(dead_code)]
    pub fn new(hwnd: HWND, snapshot: Arc<UiaTreeSnapshot>) -> Self {
        Self { hwnd, snapshot }
    }
}

impl IRawElementProviderSimple_Impl for UiaRootProvider_Impl {
    fn ProviderOptions(&self) -> windows_core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows_core::Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows_core::Result<VARIANT> {
        Ok(node_property_value(&self.snapshot, 0, propertyid))
    }

    fn HostRawElementProvider(&self) -> windows_core::Result<IRawElementProviderSimple> {
        if self.hwnd.is_invalid() {
            return Err(Error::empty());
        }
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

impl IRawElementProviderFragment_Impl for UiaRootProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows_core::Result<IRawElementProviderFragment> {
        navigate_node(self.hwnd, &self.snapshot, 0, direction)
    }

    fn GetRuntimeId(&self) -> windows_core::Result<*mut SAFEARRAY> {
        build_runtime_id(0)
    }

    fn BoundingRectangle(&self) -> windows_core::Result<UiaRect> {
        Ok(node_bounding_rect(self.hwnd, &self.snapshot, 0))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows_core::Result<*mut SAFEARRAY> {
        Ok(ptr::null_mut())
    }

    fn SetFocus(&self) -> windows_core::Result<()> {
        let enabled = self.snapshot.nodes.first().is_none_or(|n| n.is_enabled);
        if enabled {
            Ok(())
        } else {
            Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)))
        }
    }

    fn FragmentRoot(&self) -> windows_core::Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for UiaRootProvider_Impl {
    fn ElementProviderFromPoint(
        &self,
        x: f64,
        y: f64,
    ) -> windows_core::Result<IRawElementProviderFragment> {
        let (cx, cy) = if !self.hwnd.is_invalid() {
            let mut pt = POINT {
                x: x.round() as i32,
                y: y.round() as i32,
            };
            if unsafe { ScreenToClient(self.hwnd, &mut pt) }.as_bool() {
                (pt.x as f64, pt.y as f64)
            } else {
                (x, y)
            }
        } else {
            (x, y)
        };
        if let Some(hit_id) = hit_test_subtree(&self.snapshot, 0, cx, cy) {
            Ok(UiaNodeProvider::new(self.hwnd, Arc::clone(&self.snapshot), hit_id).into())
        } else {
            Ok(self.to_interface())
        }
    }

    fn GetFocus(&self) -> windows_core::Result<IRawElementProviderFragment> {
        match self.snapshot.focused_uia_id {
            Some(0) => Ok(self.to_interface()),
            Some(id) if id < self.snapshot.nodes.len() => {
                Ok(UiaNodeProvider::new(self.hwnd, Arc::clone(&self.snapshot), id).into())
            }
            _ => Err(Error::empty()),
        }
    }
}

#[allow(dead_code)]
#[windows_core::implement(IRawElementProviderSimple, IRawElementProviderFragment)]
pub struct UiaNodeProvider {
    hwnd: HWND,
    snapshot: Arc<UiaTreeSnapshot>,
    node_id: usize,
}

impl UiaNodeProvider {
    #[allow(dead_code)]
    pub fn new(hwnd: HWND, snapshot: Arc<UiaTreeSnapshot>, node_id: usize) -> Self {
        Self {
            hwnd,
            snapshot,
            node_id,
        }
    }
}

impl IRawElementProviderSimple_Impl for UiaNodeProvider_Impl {
    fn ProviderOptions(&self) -> windows_core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows_core::Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows_core::Result<VARIANT> {
        Ok(node_property_value(&self.snapshot, self.node_id, propertyid))
    }

    fn HostRawElementProvider(&self) -> windows_core::Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for UiaNodeProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows_core::Result<IRawElementProviderFragment> {
        navigate_node(self.hwnd, &self.snapshot, self.node_id, direction)
    }

    fn GetRuntimeId(&self) -> windows_core::Result<*mut SAFEARRAY> {
        build_runtime_id(self.node_id)
    }

    fn BoundingRectangle(&self) -> windows_core::Result<UiaRect> {
        Ok(node_bounding_rect(self.hwnd, &self.snapshot, self.node_id))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows_core::Result<*mut SAFEARRAY> {
        Ok(ptr::null_mut())
    }

    fn SetFocus(&self) -> windows_core::Result<()> {
        let enabled = self
            .snapshot
            .nodes
            .get(self.node_id)
            .is_some_and(|n| n.is_enabled);
        if enabled {
            Ok(())
        } else {
            Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)))
        }
    }

    fn FragmentRoot(&self) -> windows_core::Result<IRawElementProviderFragmentRoot> {
        Ok(UiaRootProvider::new(self.hwnd, Arc::clone(&self.snapshot)).into())
    }
}

#[allow(dead_code)]
pub unsafe fn handle_wm_getobject(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if (lp.0 as i32) != UiaRootObjectId {
        return None;
    }
    let snapshot =
        get_uia_snapshot(hwnd.0 as isize).unwrap_or_else(|| Arc::new(UiaTreeSnapshot::empty()));
    let provider: IRawElementProviderSimple = UiaRootProvider::new(hwnd, snapshot).into();
    Some(UiaReturnRawElementProvider(hwnd, wp, lp, &provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::layout::{build_layout, TextMetrics};
    use crate::web::{css, html};
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::System::Ole::{
        SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };
    use windows::Win32::UI::Accessibility::HeadingLevel1;
    use windows_core::{Interface, BSTR};

    struct FixedMetrics;
    impl TextMetrics for FixedMetrics {
        fn measure(
            &self,
            text: &str,
            font_px: f32,
            _w: u16,
            _i: bool,
            _m: bool,
            _f: &[String],
        ) -> (f32, f32) {
            (text.chars().count() as f32 * font_px * 0.55, font_px * 1.2)
        }
    }

    #[test]
    fn phase5b_uia_snapshot_and_com_provider_navigation_hittest() {
        let doc = html::parse_html(
            r#"<html><head><title>Madify UIA Page</title></head>
            <body style="margin:0;">
              <h1 id="main-heading">Welcome to Madify</h1>
              <nav id="top-nav" aria-label="Primary Navigation">
                <a id="docs-link" href="https://example.com/docs">Documentation</a>
              </nav>
              <button id="save-btn">Save Changes</button>
              <input id="agree-chk" type="checkbox" aria-label="Accept Terms" checked />
              <input id="search-box" type="text" aria-label="Search Web" value="rust uia" />
              <div aria-hidden="true">
                <button id="hidden-btn">Hidden Action</button>
                <p>Secret Hidden Text</p>
              </div>
            </body></html>"#,
        );
        let search_id = doc.get_element_by_id("search-box").expect("search input");
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, Some(search_id));
        let (root_box, _) = build_layout(
            &doc,
            &styles,
            800.0,
            600.0,
            1.0,
            Some(search_id),
            &FixedMetrics,
            &HashMap::new(),
        );

        let snap = build_uia_snapshot(
            &doc,
            &root_box,
            "Madify UIA Page",
            "https://example.com/",
            0.0,
            0.0,
            800.0,
            600.0,
            Some(search_id),
        );

        assert_eq!(snap.nodes[0].control_type_id, UIA_DocumentControlTypeId.0);
        assert_eq!(snap.nodes[0].name, "Madify UIA Page");
        assert!(
            !snap
                .nodes
                .iter()
                .any(|n| n.name.contains("Hidden") || n.automation_id == "hidden-btn"),
            "aria-hidden subtree must be excluded from UIA snapshot"
        );

        let heading_node = snap
            .nodes
            .iter()
            .find(|n| n.automation_id == "main-heading")
            .expect("heading node");
        assert_eq!(heading_node.control_type_id, UIA_TextControlTypeId.0);
        assert_eq!(heading_node.aria_role, "heading");
        assert_eq!(heading_node.heading_level, Some(1));
        assert_eq!(heading_node.name, "Welcome to Madify");

        let link_node = snap
            .nodes
            .iter()
            .find(|n| n.automation_id == "docs-link")
            .expect("nav hyperlink node");
        assert_eq!(link_node.control_type_id, UIA_HyperlinkControlTypeId.0);
        assert_eq!(link_node.name, "Documentation");
        assert_eq!(link_node.value.as_deref(), Some("https://example.com/docs"));

        let btn_node = snap
            .nodes
            .iter()
            .find(|n| n.automation_id == "save-btn")
            .expect("button node");
        assert_eq!(btn_node.control_type_id, UIA_ButtonControlTypeId.0);
        assert_eq!(btn_node.name, "Save Changes");
        let (bx, by, bw, bh) = btn_node.bounds_client;
        assert!(bw > 0.0 && bh > 0.0);

        let chk_node = snap
            .nodes
            .iter()
            .find(|n| n.automation_id == "agree-chk")
            .expect("checkbox node");
        assert_eq!(chk_node.control_type_id, UIA_CheckBoxControlTypeId.0);
        assert_eq!(chk_node.name, "Accept Terms");

        let edit_node = snap
            .nodes
            .iter()
            .find(|n| n.automation_id == "search-box")
            .expect("text input node");
        assert_eq!(edit_node.control_type_id, UIA_EditControlTypeId.0);
        assert_eq!(edit_node.name, "Search Web");
        assert_eq!(edit_node.value.as_deref(), Some("rust uia"));
        assert!(edit_node.is_focused);
        assert_eq!(snap.focused_uia_id, Some(edit_node.id));

        let test_key: isize = 0x5B01_0042;
        update_uia_snapshot(test_key, snap);
        let shared = get_uia_snapshot(test_key).expect("registered snapshot");

        let root_simple: IRawElementProviderSimple =
            UiaRootProvider::new(HWND::default(), Arc::clone(&shared)).into();
        let root_frag: IRawElementProviderFragment = root_simple
            .cast()
            .expect("QI IRawElementProviderFragment");
        let root_frag_root: IRawElementProviderFragmentRoot = root_simple
            .cast()
            .expect("QI IRawElementProviderFragmentRoot");

        unsafe {
            let root_name_var = root_simple
                .GetPropertyValue(UIA_NamePropertyId)
                .expect("root name");
            assert_eq!(
                BSTR::try_from(&root_name_var).expect("root name bstr").to_string(),
                "Madify UIA Page"
            );
            let root_ct_var = root_simple
                .GetPropertyValue(UIA_ControlTypePropertyId)
                .expect("root control type");
            assert_eq!(
                i32::try_from(&root_ct_var).expect("root control type i32"),
                UIA_DocumentControlTypeId.0
            );
            let fw_var = root_simple
                .GetPropertyValue(UIA_FrameworkIdPropertyId)
                .expect("framework id");
            assert_eq!(
                BSTR::try_from(&fw_var).expect("framework bstr").to_string(),
                "Madify-Engine"
            );

            let first_child = root_frag
                .Navigate(NavigateDirection_FirstChild)
                .expect("first child");
            let first_simple: IRawElementProviderSimple =
                first_child.cast().expect("first child simple");
            let h1_name = first_simple
                .GetPropertyValue(UIA_NamePropertyId)
                .expect("h1 name");
            assert_eq!(
                BSTR::try_from(&h1_name).expect("h1 name bstr").to_string(),
                "Welcome to Madify"
            );
            let h1_level = first_simple
                .GetPropertyValue(UIA_HeadingLevelPropertyId)
                .expect("h1 heading level");
            assert_eq!(
                i32::try_from(&h1_level).expect("h1 level i32"),
                HeadingLevel1.0
            );

            let prev_err = first_child
                .Navigate(NavigateDirection_PreviousSibling)
                .expect_err("first child has no previous sibling");
            assert_eq!(prev_err.code(), S_OK);

            let second_child = first_child
                .Navigate(NavigateDirection_NextSibling)
                .expect("second child (nav)");
            let second_simple: IRawElementProviderSimple =
                second_child.cast().expect("nav simple");
            let nav_name = second_simple
                .GetPropertyValue(UIA_NamePropertyId)
                .expect("nav name");
            assert_eq!(
                BSTR::try_from(&nav_name).expect("nav name bstr").to_string(),
                "Primary Navigation"
            );
            let nav_ct = second_simple
                .GetPropertyValue(UIA_ControlTypePropertyId)
                .expect("nav ct");
            assert_eq!(
                i32::try_from(&nav_ct).expect("nav ct i32"),
                UIA_GroupControlTypeId.0
            );

            let nav_link = second_child
                .Navigate(NavigateDirection_FirstChild)
                .expect("nav link child");
            let nav_link_simple: IRawElementProviderSimple =
                nav_link.cast().expect("nav link simple");
            let link_ct = nav_link_simple
                .GetPropertyValue(UIA_ControlTypePropertyId)
                .expect("link ct");
            assert_eq!(
                i32::try_from(&link_ct).expect("link ct i32"),
                UIA_HyperlinkControlTypeId.0
            );

            let psa = first_child.GetRuntimeId().expect("runtime id safearray");
            assert!(!psa.is_null());
            let lb = SafeArrayGetLBound(psa, 1).expect("lbound");
            let ub = SafeArrayGetUBound(psa, 1).expect("ubound");
            assert_eq!((lb, ub), (0, 1));
            let mut id0: i32 = 0;
            let mut id1: i32 = 0;
            let idx0 = 0i32;
            let idx1 = 1i32;
            SafeArrayGetElement(psa, &idx0, (&mut id0 as *mut i32).cast::<c_void>())
                .expect("get rid[0]");
            SafeArrayGetElement(psa, &idx1, (&mut id1 as *mut i32).cast::<c_void>())
                .expect("get rid[1]");
            SafeArrayDestroy(psa).expect("destroy safearray");
            assert_eq!(id0, UiaAppendRuntimeId as i32);
            assert_eq!(id1, 1);

            let hit_frag = root_frag_root
                .ElementProviderFromPoint(bx + bw * 0.5, by + bh * 0.5)
                .expect("hit-test button");
            let hit_simple: IRawElementProviderSimple = hit_frag.cast().expect("hit simple");
            let hit_name = hit_simple
                .GetPropertyValue(UIA_NamePropertyId)
                .expect("hit name");
            assert_eq!(
                BSTR::try_from(&hit_name).expect("hit name bstr").to_string(),
                "Save Changes"
            );
            let hit_ct = hit_simple
                .GetPropertyValue(UIA_ControlTypePropertyId)
                .expect("hit ct");
            assert_eq!(
                i32::try_from(&hit_ct).expect("hit ct i32"),
                UIA_ButtonControlTypeId.0
            );

            let focus_frag = root_frag_root.GetFocus().expect("focused provider");
            let focus_simple: IRawElementProviderSimple =
                focus_frag.cast().expect("focus simple");
            let focus_name = focus_simple
                .GetPropertyValue(UIA_NamePropertyId)
                .expect("focus name");
            assert_eq!(
                BSTR::try_from(&focus_name)
                    .expect("focus name bstr")
                    .to_string(),
                "Search Web"
            );
            let focus_ct = focus_simple
                .GetPropertyValue(UIA_ControlTypePropertyId)
                .expect("focus ct");
            assert_eq!(
                i32::try_from(&focus_ct).expect("focus ct i32"),
                UIA_EditControlTypeId.0
            );
            let focus_val = focus_simple
                .GetPropertyValue(UIA_ValueValuePropertyId)
                .expect("focus value");
            assert_eq!(
                BSTR::try_from(&focus_val).expect("focus val bstr").to_string(),
                "rust uia"
            );
            let has_focus = focus_simple
                .GetPropertyValue(UIA_HasKeyboardFocusPropertyId)
                .expect("has keyboard focus");
            assert!(bool::try_from(&has_focus).expect("has focus bool"));
        }

        remove_uia_snapshot(test_key);
        assert!(get_uia_snapshot(test_key).is_none());
    }
}
