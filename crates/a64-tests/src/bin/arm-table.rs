//! Takes what this repository uses from Arm's machine-readable architecture.
//!
//! ```sh
//! cargo run --release -p a64-tests --bin arm-table DIRECTORY && cargo fmt --all
//! ```
//!
//! DIRECTORY holds `Instructions.json` and `Registers.json` of an
//! `AARCHMRS_OPENSOURCE_A_profile_FAT` package, which Arm publishes under the BSD-3-Clause licence
//! (`spec/LICENSE-ARM`). Its other packages have other terms: don't use them. Writes
//!
//! - `spec/a64.tsv`: every A64 instruction encoding outside SVE and SME. Its name, group, mask and
//!   value; the bits that should have their value but are not checked; fields; feature condition.
//! - `crates/a64/src/names.rs`: the encodings and names of system registers and SYS operations.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

use json::Json;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let directory = env::args().nth(1).ok_or("usage: arm-table DIRECTORY")?;
    let read = |name: &str| -> Result<Json> {
        let path = Path::new(&directory).join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("reading {path:?}: {e}"))?;
        Ok(json::parse(&text).map_err(|e| format!("in {path:?}: {e}"))?)
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let write = |name: &str, text: String| {
        fs::write(root.join(name), text).map_err(|e| format!("writing {name}: {e}"))
    };
    let instructions = read("Instructions.json")?;
    let release = instructions.at("_meta")?.at("version")?.at("ref")?.text()?;
    write("spec/a64.tsv", table(&instructions, release)?)?;
    write(
        "crates/a64/src/names.rs",
        names(&read("Registers.json")?, release)?,
    )?;
    Ok(())
}

/// The lines both files begin with, as Arm's licence asks.
fn notice(release: &str, comment: &str) -> String {
    format!(
        "{comment} From Arm's machine-readable architecture {release}. Copyright (c) 2010-2026 Arm \
         Limited or its affiliates.\n{comment} BSD-3-Clause: spec/LICENSE-ARM. Written by \
         arm-table, in crates/a64-tests.\n"
    )
}

/// A bit of an encoding: 0, 1 or `x`, whether it only should have its value, and its field.
#[derive(Clone, Copy)]
struct Bit<'a> {
    value: u8,
    loose: bool,
    field: Option<&'a str>,
}

/// What the groups around an instruction say of it.
#[derive(Clone)]
struct Around<'a> {
    path: Vec<&'a str>,
    bits: [Bit<'a>; 32],
    conditions: Vec<String>,
}

fn table(json: &Json, release: &str) -> Result<String> {
    let mut out = notice(release, "#");
    out.push_str("# name\tgroup\tmask\tvalue\tloose\tfields\tcondition\n");
    for set in json.at("instructions")?.list()? {
        if set.at("name")?.text()? == "A64" {
            let bits = [Bit {
                value: b'x',
                loose: false,
                field: None,
            }; 32];
            leaves(
                set,
                &Around {
                    path: Vec::new(),
                    bits,
                    conditions: Vec::new(),
                },
                &mut out,
            )?;
        }
    }
    Ok(out)
}

/// Writes a line for every instruction below `node`.
fn leaves<'a>(node: &'a Json, around: &Around<'a>, out: &mut String) -> Result<()> {
    let name = node.at("name")?.text()?;
    let mut here = around.clone();
    let encoding = node.get("encoding").filter(|e| **e != Json::Null);
    for part in encoding.map_or(Ok(&[][..]), |e| e.at("values")?.list())? {
        let digits = |key| -> Result<&[u8]> {
            Ok(part
                .at(key)?
                .at("value")?
                .text()?
                .trim_matches('\'')
                .as_bytes())
        };
        let (value, loose) = (digits("value")?, digits("should_be_mask")?);
        let (start, width) = range(part.at("range")?)?;
        for k in 0..width {
            let bit = &mut here.bits[start + width - 1 - k];
            let new = value[k];
            if new != b'x' {
                if bit.value != b'x' && bit.value != new {
                    return Err(format!("{name} changes a bit of its group").into());
                }
                bit.value = new;
            }
            bit.loose |= loose[k] == b'1';
            let field = part.get("name").and_then(|name| name.text().ok());
            bit.field = field.filter(|field| !field.is_empty()).or(bit.field);
        }
    }
    let condition = node.get("condition").map_or(Ok(String::new()), condition)?;
    if !condition.is_empty() && !here.conditions.contains(&condition) {
        here.conditions.push(condition);
    }
    if node.at("_type")?.text()? != "Instruction.Instruction" {
        here.path.push(name);
        for child in node.get("children").map_or(Ok(&[][..]), Json::list)? {
            leaves(child, &here, out)?;
        }
        return Ok(());
    }

    let group = here.path.get(1..).unwrap_or_default();
    if matches!(group.first(), Some(&("sve" | "sme"))) {
        return Ok(());
    }
    let (mut mask, mut value, mut loose) = (0u32, 0u32, 0u32);
    // Name, highest and lowest bit.
    let mut fields: Vec<(&str, usize, usize)> = Vec::new();
    for (b, bit) in here.bits.iter().enumerate().rev() {
        if bit.value != b'x' {
            *(if bit.loose { &mut loose } else { &mut mask }) |= 1 << b;
            value |= u32::from(bit.value == b'1') << b;
        }
        let Some(field) = bit.field.filter(|_| bit.value == b'x' || bit.loose) else {
            continue;
        };
        match fields.last_mut() {
            Some((last, _, low)) if *last == field && *low == b + 1 => *low = b,
            _ => fields.push((field, b, b)),
        }
    }
    let fields: Vec<_> = fields
        .iter()
        .map(|(n, high, low)| format!("{n}:{high}:{low}"))
        .collect();
    let (group, fields) = (group.join("/"), fields.join(" "));
    let conditions = here.conditions.join(" && ");
    writeln!(
        out,
        "{name}\t{group}\t{mask:08x}\t{value:08x}\t{loose:08x}\t{fields}\t{conditions}"
    )?;
    Ok(())
}

/// A condition's tree as text, without its parts that are always true.
fn condition(json: &Json) -> Result<String> {
    if *json == Json::Null {
        return Ok(String::new());
    }
    let list = |key| -> Result<String> {
        let parts: Result<Vec<_>> = json.at(key)?.list()?.iter().map(condition).collect();
        Ok(parts?.join(","))
    };
    Ok(match json.at("_type")?.text()? {
        "AST.Bool" => if *json.at("value")? == Json::Bool(true) {
            ""
        } else {
            "false"
        }
        .into(),
        "AST.BinaryOp" => {
            let (left, right) = (condition(json.at("left")?)?, condition(json.at("right")?)?);
            match json.at("op")?.text()? {
                "&&" if left.is_empty() => right,
                "&&" if right.is_empty() || left == right => left,
                op => format!("({left} {op} {right})"),
            }
        }
        "AST.UnaryOp" => format!(
            "{}({})",
            json.at("op")?.text()?,
            condition(json.at("expr")?)?
        ),
        "AST.Function" => match (json.at("name")?.text()?, list("arguments")?) {
            ("IsFeatureImplemented", feature) => feature,
            (name, arguments) => format!("{name}({arguments})"),
        },
        "AST.Set" => format!("{{{}}}", list("values")?),
        _ => json.at("value")?.text()?.into(),
    })
}

/// The first number of a range, and how many it has.
fn range(json: &Json) -> Result<(usize, usize)> {
    Ok((json.at("start")?.number()?, json.at("width")?.number()?))
}

/// The number of an encoding's field: a constant, bits of `index`, or both joined.
fn field(json: &Json, index: usize) -> Result<usize> {
    let ones = |width: usize| (1 << width) - 1;
    let mut number = 0;
    if json.at("_type")?.text()? == "Values.EquationValue" {
        for slice in json.at("slice")?.list()? {
            let (start, width) = range(slice)?;
            number = number << width | index >> start & ones(width);
        }
        return Ok(number);
    }
    // `'011':p[3]`, `'10':n[4:3]`: a colon inside the brackets joins nothing.
    let mut rest = json.at("value")?.text()?;
    while !rest.is_empty() {
        let (part, bits) = if let Some(constant) = rest.strip_prefix('\'') {
            constant
                .split_once('\'')
                .ok_or("a constant without an end")?
        } else {
            let (_, slice) = rest.split_once('[').ok_or("neither a constant nor bits")?;
            slice.split_once(']').ok_or("bits without an end")?
        };
        if rest.starts_with('\'') {
            number = number << part.len() | usize::from_str_radix(part, 2)?;
        } else {
            let (high, low) = part.split_once([':', '-']).unwrap_or((part, part));
            let (high, low): (usize, usize) = (high.parse()?, low.parse()?);
            number = number << (high - low + 1) | index >> low & ones(high - low + 1);
        }
        rest = bits.strip_prefix(':').unwrap_or(bits);
    }
    Ok(number)
}

fn names(json: &Json, release: &str) -> Result<String> {
    // The names for MRS and MSR, and those of the operations of SYS.
    let mut registers: BTreeMap<usize, [String; 2]> = BTreeMap::new();
    let mut operations: BTreeMap<usize, String> = BTreeMap::new();
    for register in json.list()? {
        for accessor in register.get("accessors").map_or(Ok(&[][..]), Json::list)? {
            let is_system = accessor
                .at("_type")?
                .text()?
                .starts_with("Accessors.SystemAccessor");
            let name = accessor.get("name").and_then(|name| name.text().ok());
            let Some(what) = name.and_then(|name| name.strip_prefix("A64.")) else {
                continue;
            };
            // MSR of an immediate is an instruction of its own, and those with a pair are left out.
            let left_out = ["MSRimmediate", "SYSP", "TLBIP", "MRRS", "MSRRregister"];
            // SYS and SYSL: any operation, by number.
            if !is_system || left_out.contains(&what) || matches!(what, "SYS" | "SYSL") {
                continue;
            }
            let variable = accessor.get("index_variable").and_then(|v| v.text().ok());
            let mut indexes = vec![0];
            if let Some(ranges) = accessor.get("indexes") {
                let ranges: Result<Vec<_>> = ranges.list()?.iter().map(range).collect();
                indexes = ranges?.into_iter().flat_map(|(at, n)| at..at + n).collect();
            }
            let encoding = accessor
                .at("encoding")?
                .list()?
                .first()
                .ok_or("no encoding")?;
            let fields = encoding.at("encodings")?;
            let fixed = |key| Ok(fields.at(key)?.at("_type")?.text()? == "Values.Value");
            let is_register = matches!(what, "MRS" | "MSRregister");
            let all_fixed: Result<Vec<bool>> = ["op1", "CRn", "CRm", "op2"]
                .into_iter()
                .map(fixed)
                .collect();
            // S3_<op1>_<Cn>_<Cm>_<op2>: any register, by number.
            if !fixed("op0")? || !is_register && all_fixed?.contains(&false) {
                continue;
            }
            for index in indexes {
                let mut name = encoding
                    .at("asmvalue")?
                    .text()
                    .unwrap_or_default()
                    .to_owned();
                if let Some(variable) = variable {
                    name = name.replace(&format!("<{variable}>"), &index.to_string());
                }
                if name.contains('<') {
                    continue;
                }
                let mut number = 0;
                for (key, width) in [("op0", 2), ("op1", 3), ("CRn", 4), ("CRm", 4), ("op2", 3)] {
                    number = number << width | field(fields.at(key)?, index)?;
                }
                if is_register {
                    let slot = usize::from(what != "MRS");
                    registers.entry(number).or_default()[slot] = name;
                } else {
                    let name = format!("{what} {name}").trim().to_owned();
                    operations.entry(number & 0x3fff).or_insert(name);
                }
            }
        }
    }

    let mut out = notice(release, "//");
    out.push_str("\n//! The names of system registers and of the operations of SYS.\n\n");
    out.push_str("use crate::inst::SysReg;\n\n");
    out.push_str("/// Every system register Arm names: its encoding, then its name for MRS, then ");
    out.push_str("for MSR; empty\n/// where it has none.\n");
    writeln!(
        out,
        "pub(crate) static REGS: [(u16, &str, &str); {}] = [",
        registers.len()
    )?;
    for (number, [read, write]) in &registers {
        writeln!(out, "    ({number:#06x}, {read:?}, {write:?}),")?;
    }
    out.push_str("];\n\n/// The operations of SYS that have a name: op1:CRn:CRm:op2, then it.\n");
    writeln!(
        out,
        "pub(crate) static OPS: [(u16, &str); {}] = [",
        operations.len()
    )?;
    for (number, name) in &operations {
        writeln!(out, "    ({number:#06x}, {name:?}),")?;
    }
    out.push_str("];\n\n/// The registers by Arm's names.\nimpl SysReg {\n");
    let mut have = BTreeSet::new();
    for (number, names) in &registers {
        for name in names.iter().filter(|name| !name.is_empty()) {
            let name = name.to_uppercase();
            if have.insert(name.clone()) {
                writeln!(out, "    pub const {name}: SysReg = SysReg({number:#06x});")?;
            }
        }
    }
    out.push_str("}\n");
    Ok(out)
}

/// As much of JSON as Arm's package uses.
mod json {
    use std::collections::HashMap;
    use std::str::Chars;

    #[derive(PartialEq, Debug)]
    pub(super) enum Json {
        Null,
        Bool(bool),
        Number(f64),
        Text(String),
        List(Vec<Json>),
        Object(HashMap<String, Json>),
    }

    impl Json {
        pub(super) fn get(&self, key: &str) -> Option<&Json> {
            match self {
                Json::Object(fields) => fields.get(key),
                _ => None,
            }
        }
        pub(super) fn at(&self, key: &str) -> Result<&Json, String> {
            self.get(key).ok_or_else(|| format!("no `{key}`"))
        }
        pub(super) fn text(&self) -> Result<&str, String> {
            match self {
                Json::Text(text) => Ok(text),
                _ => Err("not a string".into()),
            }
        }
        pub(super) fn number(&self) -> Result<usize, String> {
            match self {
                Json::Number(number) => Ok(*number as usize),
                _ => Err("not a number".into()),
            }
        }
        pub(super) fn list(&self) -> Result<&[Json], String> {
            match self {
                Json::List(list) => Ok(list),
                _ => Err("not a list".into()),
            }
        }
    }

    pub(super) fn parse(text: &str) -> Result<Json, String> {
        let mut rest = text.chars();
        value(&mut rest).ok_or_else(|| {
            format!(
                "not JSON as Arm writes it, at byte {}",
                text.len() - rest.as_str().len()
            )
        })
    }

    fn skip(rest: &mut Chars<'_>) {
        *rest = rest.as_str().trim_start().chars();
    }

    /// Takes `what` if it comes next.
    fn take(rest: &mut Chars<'_>, what: &str) -> Option<()> {
        *rest = rest.as_str().strip_prefix(what)?.chars();
        Some(())
    }

    fn value(rest: &mut Chars<'_>) -> Option<Json> {
        skip(rest);
        match rest.as_str().chars().next()? {
            'n' => take(rest, "null").map(|()| Json::Null),
            't' => take(rest, "true").map(|()| Json::Bool(true)),
            'f' => take(rest, "false").map(|()| Json::Bool(false)),
            '"' => string(rest).map(Json::Text),
            '[' => items(rest, ']', value).map(Json::List),
            '{' => {
                let field = |rest: &mut Chars<'_>| {
                    skip(rest);
                    let key = string(rest)?;
                    skip(rest);
                    take(rest, ":")?;
                    Some((key, value(rest)?))
                };
                Some(Json::Object(items(rest, '}', field)?.into_iter().collect()))
            }
            _ => {
                let text = rest.as_str();
                let is_number =
                    |c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E');
                let end = text.find(|c| !is_number(c)).unwrap_or(text.len());
                *rest = text[end..].chars();
                text[..end].parse().ok().map(Json::Number)
            }
        }
    }

    /// What stands between the bracket that comes next and `end`, separated by commas.
    fn items<T>(
        rest: &mut Chars<'_>,
        end: char,
        mut item: impl FnMut(&mut Chars<'_>) -> Option<T>,
    ) -> Option<Vec<T>> {
        rest.next();
        skip(rest);
        let mut items = Vec::new();
        if rest.as_str().starts_with(end) {
            rest.next();
            return Some(items);
        }
        loop {
            items.push(item(rest)?);
            skip(rest);
            match rest.next()? {
                ',' => {}
                c if c == end => return Some(items),
                _ => return None,
            }
        }
    }

    fn string(rest: &mut Chars<'_>) -> Option<String> {
        take(rest, "\"")?;
        let mut text = String::new();
        loop {
            match rest.next()? {
                '"' => return Some(text),
                '\\' => text.push(match rest.next()? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'u' => {
                        let (hex, after) = rest.as_str().split_at_checked(4)?;
                        *rest = after.chars();
                        // Half of a pair stands for a character no name here has.
                        char::from_u32(u32::from_str_radix(hex, 16).ok()?).unwrap_or('\u{fffd}')
                    }
                    c => c,
                }),
                c => text.push(c),
            }
        }
    }
}
