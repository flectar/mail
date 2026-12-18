//! iCalendar objects (RFC 5545 section 3.4) as trees of components whose
//! properties are content lines.

use std::borrow::Cow;

use super::Error;
use crate::carddav::vcard::{render, unfold};
use crate::jsconvert::line::{Line, parse_line, write_line};

/// Components nest no deeper than this; RFC 5545 needs three levels.
const MAX_DEPTH: usize = 16;

/// One component. Names are uppercase.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Component {
    pub name: String,
    pub properties: Vec<Line>,
    pub components: Vec<Component>,
}

impl Component {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            ..Self::default()
        }
    }

    /// The first property of this name.
    pub fn property(&self, name: &str) -> Option<&Line> {
        self.properties.iter().find(|line| line.name == name)
    }

    /// Every property of this name, in order.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Line> + 'a {
        self.properties.iter().filter(move |line| line.name == name)
    }

    /// The subcomponents of this name, in order.
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Component> + 'a {
        self.components
            .iter()
            .filter(move |component| component.name == name)
    }

    pub fn push(&mut self, line: Line) {
        self.properties.push(line);
    }

    fn write<'a>(&'a self, out: &mut Vec<Cow<'a, str>>) {
        out.push(Cow::Owned(format!("BEGIN:{}", self.name)));
        for line in &self.properties {
            out.push(Cow::Owned(write_line(line)));
        }
        for component in &self.components {
            component.write(out);
        }
        out.push(Cow::Owned(format!("END:{}", self.name)));
    }
}

/// The one VCALENDAR of an iCalendar stream. Lines outside it are
/// ignored. An END that names no open component is ignored, one that
/// names an outer component ends the components inside it too, and
/// components the input leaves open end with it.
pub(super) fn parse(input: &str) -> Result<Component, Error> {
    let mut stack: Vec<Component> = Vec::new();
    let mut calendar: Option<Component> = None;
    for raw in unfold(input) {
        if raw.trim().is_empty() {
            continue;
        }
        let Some(mut line) = parse_line(&raw) else {
            continue;
        };
        // iCalendar has no groups: a dot belongs to the name.
        if let Some(group) = line.group.take() {
            line.name = format!("{}.{}", group.to_ascii_uppercase(), line.name);
        }
        match line.name.as_str() {
            "BEGIN" => {
                let name = line.value.trim().to_ascii_uppercase();
                if stack.is_empty() {
                    if name != "VCALENDAR" {
                        continue;
                    }
                    if calendar.is_some() {
                        return Err(Error::new("more than one iCalendar object"));
                    }
                }
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::new("components nest too deep"));
                }
                stack.push(Component::new(&name));
            }
            "END" => {
                let name = line.value.trim().to_ascii_uppercase();
                if !stack.iter().any(|component| component.name == name) {
                    continue;
                }
                while let Some(component) = stack.pop() {
                    let done = component.name == name;
                    match stack.last_mut() {
                        Some(parent) => parent.components.push(component),
                        None => calendar = Some(component),
                    }
                    if done {
                        break;
                    }
                }
            }
            _ => {
                if let Some(current) = stack.last_mut() {
                    current.properties.push(line);
                }
            }
        }
    }
    while let Some(component) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.components.push(component),
            None => calendar = Some(component),
        }
    }
    calendar.ok_or_else(|| Error::new("no iCalendar object"))
}

/// The iCalendar stream of a component, with CRLF line ends and lines
/// folded at 75 octets.
pub(super) fn write(calendar: &Component) -> String {
    let mut lines = Vec::new();
    calendar.write(&mut lines);
    render(lines)
}
