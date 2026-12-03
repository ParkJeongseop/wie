//! The stock controls: menus, static text and text entry. They share one record and the first
//! eleven methods; what each draws is plain, in the display's own colours.

use alloc::vec::Vec;

use bytemuck::{Pod, Zeroable};

use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use crate::encoding::{decode, wide_from_bytes};

use super::{
    Brew, Interface, add_ref, alloc,
    bitmap::{self, ROP_COPY, Rect, pack565},
    display::{self, Display},
    file::normalize,
    free, generic,
    memory::{read_string, read_wide, write_wide},
    release, text,
};

const EVENT_KEY: u32 = 0x100;
const EVENT_COMMAND: u32 = 0x200;

const KEY_0: u32 = 0xe021;
const KEY_POUND: u32 = 0xe02c;
const KEY_CLEAR: u32 = 0xe030;
const KEY_UP: u32 = 0xe031;
const KEY_DOWN: u32 = 0xe032;
const KEY_LEFT: u32 = 0xe033;
const KEY_RIGHT: u32 = 0xe034;
const KEY_SELECT: u32 = 0xe035;

/// The soft key menu's class: its items sit side by side.
const CLASS_SOFTKEY: u32 = 0x0100_3001;

const FONT_NORMAL: u32 = 0x8000;
const FONT_BOLD: u32 = 0x8001;
const ROW: i32 = 14;
const ITEM: u32 = 16;

const WHITE: u32 = 0xffff;
const BLACK: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Control {
    vtable: u32,
    references: u32,
    rect: [i16; 4],
    properties: u32,
    active: u32,
    /// Guest copies of the title and the text, as wide strings.
    title: u32,
    text: u32,
    /// Menu items: sixteen bytes each, the identifier, the text and the item's data.
    items: u32,
    count: u32,
    capacity: u32,
    selected: u32,
    class: u32,
    limit: u32,
    scroll: u32,
}

impl Control {
    fn area(&self) -> Rect {
        Rect::new(self.rect[0] as i32, self.rect[1] as i32, self.rect[2] as i32, self.rect[3] as i32)
    }

    fn item(&self, core: &ArmCore, index: u32) -> Result<[u32; 4]> {
        read_generic(core, self.items + index * ITEM)
    }

    fn position(&self, core: &ArmCore, id: u32) -> Result<Option<u32>> {
        for index in 0..self.count {
            if self.item(core, index)?[0] == id {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
}

/// Stores a wide string in a block of its own, replacing the one `slot` held.
fn store(core: &mut ArmCore, slot: &mut u32, units: &[u16]) -> Result<()> {
    free(core, *slot)?;
    *slot = alloc(core, units.len() as u32 * 2 + 2)?;
    write_wide(core, *slot, units)
}

/// The text a control is given: a string, or else a string resource.
async fn given_text(core: &ArmCore, brew: &Brew, file: u32, id: u32, string: u32) -> Result<Vec<u16>> {
    if string != 0 {
        return read_wide(core, string);
    }
    if file == 0 {
        return Ok(Vec::new());
    }
    let name = normalize(&read_string(core, file)?);
    Ok(brew.resources(&name).await.and_then(|x| x.string(id as u16)).unwrap_or_default())
}

/// Breaks text into lines no wider than `width`.
fn wrap(brew: &Brew, units: &[u16], width: i32) -> Vec<Vec<u16>> {
    let font = brew.system.platform().font().clone();
    let mut lines = Vec::new();
    for paragraph in units.split(|&x| x == b'\n' as u16) {
        let mut rest: &[u16] = paragraph;
        loop {
            let (fits, _) = text::fit(&font, FONT_NORMAL, rest, width.max(1));
            let fits = fits.max(1).min(rest.len());
            lines.push(rest[..fits].to_vec());
            rest = &rest[fits..];
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
}

struct Painter<'a> {
    brew: &'a Brew,
    display: Display,
    clip: Rect,
}

impl Painter<'_> {
    fn fill(&self, core: &mut ArmCore, rect: Rect, color: u32) -> Result<()> {
        bitmap::fill(core, self.display.destination, rect, self.clip, color, ROP_COPY)
    }

    fn text(&self, core: &mut ArmCore, font: u32, units: &[u16], x: i32, y: i32, color: u32) -> Result<()> {
        let platform_font = self.brew.system.platform().font().clone();
        text::draw(core, &platform_font, font, self.display.destination, self.clip, units, x, y, color)
    }
}

fn redraw(core: &mut ArmCore, brew: &Brew, interface: Interface, control: &Control) -> Result<()> {
    let display = Display::read(core, brew.state.lock().display)?;
    let area = control.area();
    if area.is_empty() {
        return Ok(());
    }
    let painter = Painter {
        brew,
        display,
        clip: display.clip().intersect(&area),
    };
    let highlight = pack565(0, 0, 128);
    painter.fill(core, area, WHITE)?;

    let mut top = area.y;
    if control.title != 0 && control.class != CLASS_SOFTKEY {
        let title = read_wide(core, control.title)?;
        if !title.is_empty() {
            painter.fill(core, Rect::new(area.x, top, area.width, ROW), highlight)?;
            painter.text(core, FONT_BOLD, &title, area.x + 2, top + 1, WHITE)?;
            top += ROW;
        }
    }

    match interface {
        Interface::MenuCtl if control.class == CLASS_SOFTKEY => {
            let width = area.width / control.count.max(1) as i32;
            for index in 0..control.count {
                let item = control.item(core, index)?;
                let label = read_wide(core, item[1])?;
                let cell = Rect::new(area.x + index as i32 * width, area.y, width, area.height);
                let selected = index == control.selected && control.active != 0;
                painter.fill(core, cell, if selected { highlight } else { WHITE })?;
                painter.text(core, FONT_NORMAL, &label, cell.x + 2, cell.y + 1, if selected { WHITE } else { BLACK })?;
            }
        }
        Interface::MenuCtl => {
            let rows = ((area.y + area.height - top) / ROW).max(1) as u32;
            let first = control.selected.saturating_sub(rows - 1);
            for index in first..control.count.min(first + rows) {
                let item = control.item(core, index)?;
                let label = read_wide(core, item[1])?;
                let row = Rect::new(area.x, top + (index - first) as i32 * ROW, area.width, ROW);
                let selected = index == control.selected;
                painter.fill(core, row, if selected { highlight } else { WHITE })?;
                painter.text(core, FONT_NORMAL, &label, row.x + 3, row.y + 1, if selected { WHITE } else { BLACK })?;
            }
        }
        _ => {
            let units = read_wide(core, control.text)?;
            let lines = wrap(brew, &units, area.width - 4);
            for (index, line) in lines.iter().skip(control.scroll as usize).enumerate() {
                let y = top + 1 + index as i32 * ROW;
                if y + ROW > area.y + area.height + ROW / 2 {
                    break;
                }
                painter.text(core, FONT_NORMAL, line, area.x + 2, y, BLACK)?;
            }
            if interface == Interface::TextCtl {
                display::frame(
                    core,
                    display.destination,
                    painter.clip,
                    Rect::new(area.x, top, area.width, area.y + area.height - top),
                    BLACK,
                )?;
            }
        }
    }
    display::present(core, brew)
}

/// Handles an event for a control. Returns whether the control took it.
async fn handle_event(core: &mut ArmCore, brew: &Brew, interface: Interface, object: u32, event: u32, key: u32) -> Result<u32> {
    let mut control: Control = read_generic(core, object)?;
    if control.active == 0 || event != EVENT_KEY {
        return Ok(0);
    }
    match interface {
        Interface::MenuCtl => {
            let (back, forward) = if control.class == CLASS_SOFTKEY {
                (KEY_LEFT, KEY_RIGHT)
            } else {
                (KEY_UP, KEY_DOWN)
            };
            if control.count == 0 {
                return Ok(0);
            }
            if key == back || key == forward {
                control.selected = if key == back {
                    (control.selected + control.count - 1) % control.count
                } else {
                    (control.selected + 1) % control.count
                };
                write_generic(core, object, control)?;
                redraw(core, brew, interface, &control)?;
                Ok(1)
            } else if key == KEY_SELECT {
                let item = control.item(core, control.selected)?;
                brew.state.lock().posted.push([EVENT_COMMAND, item[0], item[2]]);
                Ok(1)
            } else {
                Ok(0)
            }
        }
        Interface::TextCtl => {
            let mut units = read_wide(core, control.text)?;
            if (KEY_0..=KEY_POUND).contains(&key) {
                // The handset's own entry method stands in for multi-tap input.
                let current = decode(&units);
                if let Some(entered) = brew.system.platform().text_input(&current).await {
                    units = entered.encode_utf16().collect();
                } else if key < KEY_0 + 10 {
                    units.push(b'0' as u16 + (key - KEY_0) as u16);
                }
            } else if key == KEY_CLEAR && !units.is_empty() {
                units.pop();
            } else {
                return Ok(0);
            }
            if control.limit != 0 {
                units.truncate(control.limit as usize);
            }
            store(core, &mut control.text, &units)?;
            write_generic(core, object, control)?;
            redraw(core, brew, interface, &control)?;
            Ok(1)
        }
        _ => {
            if key != KEY_UP && key != KEY_DOWN {
                return Ok(0);
            }
            control.scroll = if key == KEY_UP {
                control.scroll.saturating_sub(1)
            } else {
                control.scroll + 1
            };
            write_generic(core, object, control)?;
            redraw(core, brew, interface, &control)?;
            Ok(1)
        }
    }
}

async fn add_item(core: &mut ArmCore, control: &mut Control, id: u32, label: &[u16], data: u32) -> Result<()> {
    if control.count == control.capacity {
        let capacity = (control.capacity * 2).max(8);
        let items = alloc(core, capacity * ITEM)?;
        for index in 0..control.count {
            let item = control.item(core, index)?;
            write_generic(core, items + index * ITEM, item)?;
        }
        free(core, control.items)?;
        control.items = items;
        control.capacity = capacity;
    }
    let mut text = 0;
    store(core, &mut text, label)?;
    write_generic(core, control.items + control.count * ITEM, [id, text, data, 0])?;
    control.count += 1;
    Ok(())
}

fn clear_items(core: &mut ArmCore, control: &mut Control) -> Result<()> {
    for index in 0..control.count {
        let item = control.item(core, index)?;
        free(core, item[1])?;
    }
    control.count = 0;
    control.selected = 0;
    Ok(())
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, interface: Interface, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let a: [u32; 5] = [
        core.read_param(1)?,
        core.read_param(2)?,
        core.read_param(3)?,
        core.read_param(4).unwrap_or(0),
        core.read_param(5).unwrap_or(0),
    ];
    let mut control: Control = read_generic(core, object)?;
    let name = interface.methods().get(method as usize).copied().unwrap_or("?");
    if method >= 2 {
        tracing::debug!("{interface:?}::{name}({:#x}, {:#x}, {:#x}, {:#x})", a[0], a[1], a[2], a[3]);
    }
    match (method, name) {
        (0, _) => return add_ref(core, object),
        (1, _) => {
            let left = release(core, object)?;
            if left == 0 {
                clear_items(core, &mut control)?;
                free(core, control.items)?;
                free(core, control.title)?;
                free(core, control.text)?;
                free(core, object)?;
            }
            return Ok(left);
        }
        (2, _) => return handle_event(core, brew, interface, object, a[0] & 0xffff, a[1] & 0xffff).await,
        (3, _) => {
            redraw(core, brew, interface, &control)?;
            return Ok(1);
        }
        (4, _) => {
            control.active = a[0] & 0xff;
            write_generic(core, object, control)?;
            if control.active != 0 {
                redraw(core, brew, interface, &control)?;
            }
            return Ok(0);
        }
        (5, _) => return Ok(control.active),
        (6, _) => control.rect = read_generic(core, a[0])?,
        (7, _) => {
            write_generic(core, a[0], control.rect)?;
            return Ok(0);
        }
        (8, _) => control.properties = a[0],
        (9, _) => return Ok(control.properties),
        (10, _) => {
            clear_items(core, &mut control)?;
            control.active = 0;
            control.scroll = 0;
            let (mut title, mut body) = (control.title, control.text);
            store(core, &mut title, &[])?;
            store(core, &mut body, &[])?;
            (control.title, control.text) = (title, body);
        }
        (_, "SetTitle") => {
            let title = given_text(core, brew, a[0], a[1], a[2]).await?;
            let mut slot = control.title;
            store(core, &mut slot, &title)?;
            control.title = slot;
        }
        (_, "AddItem") => {
            let label = given_text(core, brew, a[0], a[1], a[3]).await?;
            add_item(core, &mut control, a[2] & 0xffff, &label, a[4]).await?;
        }
        (_, "AddItemEx") => {
            let record: [u32; 4] = read_generic(core, a[0])?;
            let ids: [u16; 4] = read_generic(core, a[0] + 16)?;
            let data: u32 = read_generic(core, a[0] + 24)?;
            let label = given_text(core, brew, record[3], ids[0] as u32, record[0]).await?;
            add_item(core, &mut control, ids[3] as u32, &label, data).await?;
        }
        (_, "GetItemData") => {
            let Some(index) = control.position(core, a[0] & 0xffff)? else {
                return Ok(0);
            };
            let item = control.item(core, index)?;
            write_generic(core, a[1], item[2])?;
            return Ok(1);
        }
        (_, "DeleteItem") => {
            let Some(index) = control.position(core, a[0] & 0xffff)? else {
                return Ok(0);
            };
            let removed = control.item(core, index)?;
            free(core, removed[1])?;
            for later in index + 1..control.count {
                let item = control.item(core, later)?;
                write_generic(core, control.items + (later - 1) * ITEM, item)?;
            }
            control.count -= 1;
            control.selected = control.selected.min(control.count.saturating_sub(1));
        }
        (_, "DeleteAll") => clear_items(core, &mut control)?,
        (_, "SetSel") => {
            if let Some(index) = control.position(core, a[0] & 0xffff)? {
                control.selected = index;
            }
        }
        (_, "GetSel") => {
            return Ok(if control.count == 0 {
                0
            } else {
                control.item(core, control.selected)?[0]
            });
        }
        (_, "SetItemText") => {
            if let Some(index) = control.position(core, a[0] & 0xffff)? {
                let label = given_text(core, brew, a[1], a[2], a[3]).await?;
                let mut item = control.item(core, index)?;
                store(core, &mut item[1], &label)?;
                write_generic(core, control.items + index * ITEM, item)?;
            }
        }
        (_, "GetItemCount") => return Ok(control.count),
        (_, "GetItemID") => {
            return Ok(if a[0] < control.count { control.item(core, a[0])?[0] } else { 0 });
        }
        (_, "EnableCommand" | "SetStyle" | "SetColors" | "SetFont" | "SetSoftKeyMenu" | "SetCursorPos" | "SetSelection" | "SetSelEx") => {
            return Ok(0);
        }
        (11, "SetText") => {
            // Static text: a title and a body.
            let (title, body) = (read_wide(core, a[0])?, read_wide(core, a[1])?);
            let (mut title_slot, mut text_slot) = (control.title, control.text);
            store(core, &mut title_slot, &title)?;
            store(core, &mut text_slot, &body)?;
            (control.title, control.text, control.scroll) = (title_slot, text_slot, 0);
        }
        (12, "SetText") => {
            let mut units = read_wide(core, a[0])?;
            if (a[1] as i32) >= 0 {
                units.truncate(a[1] as usize);
            }
            let mut slot = control.text;
            store(core, &mut slot, &units)?;
            control.text = slot;
        }
        (_, "SetTextEx") => {
            let bytes = read_string(core, a[0])?;
            let mut units = if a[2] & 0xff != 0 { read_wide(core, control.text)? } else { Vec::new() };
            units.extend(wide_from_bytes(&bytes));
            let mut slot = control.text;
            store(core, &mut slot, &units)?;
            control.text = slot;
        }
        (_, "GetText") => {
            let mut units = read_wide(core, control.text)?;
            units.truncate((a[1] as usize).saturating_sub(1));
            if a[1] != 0 {
                write_wide(core, a[0], &units)?;
            }
            return Ok(1);
        }
        (_, "GetTextPtr") => {
            if control.text == 0 {
                let mut slot = 0;
                store(core, &mut slot, &[])?;
                control.text = slot;
                write_generic(core, object, control)?;
            }
            return Ok(control.text);
        }
        (_, "SetMaxSize") => control.limit = a[0] & 0xffff,
        (_, "GoToLine") => control.scroll = a[0],
        (_, "IsScrollable") => {
            let units = read_wide(core, control.text)?;
            let lines = wrap(brew, &units, control.area().width - 4).len() as i32;
            return Ok((lines * ROW > control.area().height) as u32);
        }
        (_, "GetCursorPos") => return Ok(read_wide(core, control.text)?.len() as u32),
        (_, "SetInputMode" | "GetInputMode" | "EnumNextMode") => return Ok(0),
        _ => return generic(core, brew, interface, method),
    }
    write_generic(core, object, control)?;
    Ok(1)
}

/// Remembers which class a new control was made as.
pub fn created(core: &mut ArmCore, object: u32, class: u32) -> Result<()> {
    let mut control: Control = read_generic(core, object)?;
    control.class = class;
    write_generic(core, object, control)
}

/// Draws a message box over the screen: a framed panel with a title bar and wrapped text.
pub fn message_box(core: &mut ArmCore, brew: &Brew, title: &[u16], body: &[u16]) -> Result<()> {
    let display = Display::read(core, brew.state.lock().display)?;
    let (width, height) = brew.screen_size();
    let lines = wrap(brew, body, width as i32 - 16);
    let panel_height = ((lines.len() as i32 + 1) * ROW + 8).min(height as i32 - 8);
    let panel = Rect::new(4, (height as i32 - panel_height) / 2, width as i32 - 8, panel_height);
    let painter = Painter { brew, display, clip: panel };
    painter.fill(core, panel, WHITE)?;
    painter.fill(core, Rect::new(panel.x, panel.y, panel.width, ROW), pack565(0, 0, 128))?;
    painter.text(core, FONT_BOLD, title, panel.x + 3, panel.y + 1, WHITE)?;
    for (index, line) in lines.iter().enumerate() {
        painter.text(core, FONT_NORMAL, line, panel.x + 4, panel.y + ROW + 4 + index as i32 * ROW, BLACK)?;
    }
    display::frame(core, display.destination, panel, panel, BLACK)?;
    display::present(core, brew)
}
