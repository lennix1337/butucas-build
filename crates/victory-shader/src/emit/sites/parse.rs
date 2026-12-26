//! [`super::TABLE_FILE`] read into the sites. What is read is kept for the life of the
//! process (the sites hand out `'static` slices).

use toml::{Table, Value};

use super::{Body, Cap, Commit, Entry, Field, Flags, Mask, Meaning, Site, Tmin, View};
use crate::ir::Reg;

type Read<T> = Result<T, String>;

pub(super) fn table(text: &str) -> Read<Vec<Entry>> {
    let top: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    array(&top, "program")?
        .iter()
        .map(|p| {
            let p = as_table(p)?;
            let hash = get(p, "hash")?.as_str().and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok());
            let sites = array(p, "site")?.iter().enumerate().map(|(k, s)| site(as_table(s)?, k)).collect::<Read<Vec<_>>>()?;
            let sites = paired(sites, &array(p, "site")?.iter().map(|s| pair_of(as_table(s)?)).collect::<Read<Vec<_>>>()?)?;
            Ok(Entry { hash: hash.ok_or("a program's hash is not a hex string")?, sites: sites.leak(), completed: crate::asked::Memo::new() })
        })
        .collect()
}

/// A site's `pair = m`: the other site whose committed hits one block after both reads.
fn pair_of(t: &Table) -> Read<Option<usize>> {
    t.get("pair").map(number).transpose()
}

/// The groups of `sites` from their pairs, which must name each other.
fn paired(mut sites: Vec<Site>, pairs: &[Option<usize>]) -> Read<Vec<Site>> {
    for (k, pair) in pairs.iter().enumerate() {
        if let Some(m) = *pair {
            if m == k || pairs.get(m).copied().flatten() != Some(k) {
                return Err(format!("site {k}: pair: the other site does not name this one"));
            }
            sites[k].group = k.min(m);
        }
    }
    Ok(sites)
}

/// One site, the `k`th of its program.
fn site(t: &Table, k: usize) -> Read<Site> {
    let tmin = match t.get("tmin") {
        Some(v) => Tmin::Const(v.as_float().ok_or("tmin is not a float")? as f32),
        None => Tmin::Reg { reg: number(get(t, "tmin_reg")?)?, test: number(get(t, "tmin_test")?)? },
    };
    let body = match t.get("body") {
        Some(b) => Some(body(as_table(b)?)?),
        None => None,
    };
    Ok(Site {
        entry: number(get(t, "entry")?)?,
        exit: number(get(t, "exit")?)?,
        test: number(get(t, "test")?)?,
        bottom: t.get("bottom").map(number).transpose()?,
        ray: list(t, "ray", number)?.try_into().map_err(|_| "ray is not seven registers")?,
        view: View::Table(number(get(t, "view")?)?),
        roots: list(t, "roots", number)?.leak(),
        flags: Flags { fixed: number(get(t, "flags")?)?, reg: None, commits_all: false },
        mask: Mask::Const(number(get(t, "mask")?)?),
        tmin,
        cap: Cap::None,
        outputs: list(t, "outputs", meaning)?.leak(),
        loads: list(t, "loads", load)?.leak(),
        body,
        group: k,
    })
}

fn body(t: &Table) -> Read<Body> {
    let commit = match t.get("commit_eq") {
        Some(v) => Commit::Eq(number(v)?),
        None => Commit::Ne(number(get(t, "commit_ne")?)?),
    };
    Ok(Body {
        c: number(get(t, "c")?)?,
        j: number(get(t, "j")?)?,
        decision: number(get(t, "decision")?)?,
        commit,
        candidates: list(t, "candidates", meaning)?.into_iter().map(|(r, m)| (Reg::V(r), m)).collect::<Vec<_>>().leak(),
        loads: list(t, "loads", load)?.leak(),
    })
}

fn get<'a>(t: &'a Table, key: &str) -> Read<&'a Value> {
    t.get(key).ok_or_else(|| format!("{key} is missing"))
}

fn as_table(v: &Value) -> Read<&Table> {
    v.as_table().ok_or_else(|| "not a table".into())
}

fn array<'a>(t: &'a Table, key: &str) -> Read<&'a Vec<Value>> {
    get(t, key)?.as_array().ok_or_else(|| format!("{key} is not an array"))
}

fn list<T>(t: &Table, key: &str, of: impl Fn(&Value) -> Read<T>) -> Read<Vec<T>> {
    array(t, key)?.iter().map(of).collect()
}

fn number<T: TryFrom<i64>>(v: &Value) -> Read<T> {
    v.as_integer().and_then(|n| T::try_from(n).ok()).ok_or_else(|| format!("not a number in range: {v}"))
}

/// A `[number, "name"]` pair.
fn pair(v: &Value) -> Read<(&Value, &str)> {
    match v.as_array().map(Vec::as_slice) {
        Some([a, b]) => Ok((a, b.as_str().ok_or("not a name")?)),
        _ => Err(format!("not a pair: {v}")),
    }
}

fn meaning(v: &Value) -> Read<(u8, Meaning)> {
    let (reg, name) = pair(v)?;
    let meaning = match name {
        "Hit" => Meaning::Hit,
        "Instance" => Meaning::Instance,
        "Zero" => Meaning::Zero,
        "CommittedTOrEntry" => Meaning::CommittedTOrEntry,
        "T" => Meaning::T,
        "HitKind" => Meaning::HitKind,
        "BaryI" => Meaning::BaryI,
        "BaryJ" => Meaning::BaryJ,
        _ => return Err(format!("no such meaning: {name}")),
    };
    Ok((number(reg)?, meaning))
}

fn load(v: &Value) -> Read<(usize, Field)> {
    let (at, name) = pair(v)?;
    let field = match name {
        "InstanceId" => Field::InstanceId,
        "Contribution" => Field::Contribution,
        "Base" => Field::Base,
        "InstanceIndex" => Field::InstanceIndex,
        "Geometry" => Field::Geometry,
        "Primitive" => Field::Primitive,
        _ => return Err(format!("no such field: {name}")),
    };
    Ok((number(at)?, field))
}
