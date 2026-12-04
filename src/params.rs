//! Shell parameters: one store for scalars, arrays and associative
//! arrays, each carrying zsh attributes (`typeset` flags), plus the
//! function-local scopes that `local` and `typeset` create.

use crate::fxhash::HashMap;
use crate::types::Shell;
use std::collections::BTreeMap;

pub const EXPORT: u32 = 1 << 0;
pub const READONLY: u32 = 1 << 1;
pub const INTEGER: u32 = 1 << 3; // -i: value is an integer, `base` its base
pub const FLOAT_E: u32 = 1 << 4; // -E: float, scientific notation
pub const FLOAT_F: u32 = 1 << 5; // -F: float, fixed point
pub const LOWER: u32 = 1 << 6; // -l
pub const UPPER: u32 = 1 << 7; // -u
pub const LEFT: u32 = 1 << 8; // -L: left justify to `width`
pub const RIGHT_B: u32 = 1 << 9; // -R: right justify with blanks
pub const RIGHT_Z: u32 = 1 << 10; // -Z: right justify with zeros
pub const UNIQUE: u32 = 1 << 11; // -U: arrays keep the first of duplicates
pub const HIDE: u32 = 1 << 12; // -h
pub const HIDEVAL: u32 = 1 << 13; // -H: typeset does not show the value
pub const TAG: u32 = 1 << 14; // -t
pub const NAMEREF: u32 = 1 << 15; // -n: the value names another parameter
pub const SPECIAL: u32 = 1 << 16;
pub const UNSET: u32 = 1 << 17; // declared but without a value
pub const DECLARED: u32 = 1 << 18;
// zsh/param/private: a local only its own function sees.
pub const PRIVATE: u32 = 1 << 19;
// Stands in for a private parameter hidden from the code running, when
// nothing lies beneath it.
pub const PRIVATE_HIDDEN: u32 = 1 << 20;

pub const NUMERIC: u32 = INTEGER | FLOAT_E | FLOAT_F;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Scalar(String),
    Array(Vec<String>),
    Assoc(BTreeMap<String, String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub value: Value,
    pub attrs: u32,
    // -L/-R/-Z width; 0 means "from the first value assigned".
    pub width: usize,
    // -i base or -E/-F digits; 0 means the default.
    pub base: u32,
    // A tied scalar/array pair (`typeset -T`, PATH/path): the other name
    // and the separator.
    pub tie: Option<(String, String)>,
    // Function depth that created it; 0 for globals.
    pub level: usize,
    // A nameref: the level of the parameter it was bound to, which it
    // keeps referring to even when a later local hides that one.
    pub ref_level: Option<usize>,
}

impl Param {
    pub fn scalar(v: impl Into<String>) -> Param {
        Param::with(Value::Scalar(v.into()))
    }

    pub fn with(value: Value) -> Param {
        Param {
            value,
            attrs: 0,
            width: 0,
            base: 0,
            tie: None,
            level: 0,
            ref_level: None,
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self.value, Value::Array(_))
    }

    pub fn is_assoc(&self) -> bool {
        matches!(self.value, Value::Assoc(_))
    }

    /// The value as `$name` gives it, arrays joined with spaces. Scalars
    /// are shown through their attributes: integers in their base, floats
    /// in their format and precision, case conversion and justification.
    pub fn text(&self) -> String {
        match &self.value {
            Value::Scalar(s) => self.display(s),
            Value::Array(a) => a.join(" "),
            Value::Assoc(m) => m.values().cloned().collect::<Vec<_>>().join(" "),
        }
    }

    pub fn is_set(&self) -> bool {
        self.attrs & UNSET == 0
    }

    fn display(&self, raw: &str) -> String {
        let a = self.attrs;
        let mut v = if a & INTEGER != 0 {
            match raw.trim().parse::<i64>() {
                Ok(n) => crate::shell::format_int(n, self.base),
                Err(_) => raw.to_string(),
            }
        } else if a & (FLOAT_E | FLOAT_F) != 0 {
            match raw.trim().parse::<f64>() {
                Ok(f) => crate::shell::format_float(f, a, self.base),
                Err(_) => raw.to_string(),
            }
        } else {
            raw.to_string()
        };
        if a & LOWER != 0 {
            v = v.to_lowercase();
        }
        if a & UPPER != 0 {
            v = v.to_uppercase();
        }
        if a & (LEFT | RIGHT_B | RIGHT_Z) != 0 {
            let width = if self.width == 0 {
                raw.chars().count()
            } else {
                self.width
            };
            v = crate::shell::justify(&v, a, width);
        }
        v
    }
}

/// Built-in tied pairs: (scalar, array).
pub const DEFAULT_TIES: &[(&str, &str)] = &[
    ("PATH", "path"),
    ("FPATH", "fpath"),
    ("CDPATH", "cdpath"),
    ("MANPATH", "manpath"),
    ("MODULE_PATH", "module_path"),
    ("MAILPATH", "mailpath"),
    ("FIGNORE", "fignore"),
    ("WATCH", "watch"),
];

pub fn split_tied(value: &str, sep: &str) -> Vec<String> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split(sep).map(|s| s.to_string()).collect()
    }
}

/// Where a nameref chain finally points, honoring each link's bound scope.
#[derive(Clone, Debug)]
pub struct ResolvedRef {
    pub name: String,
    /// `None`: target is in `params` (or absent). `Some(Some(j))`: in
    /// `local_scopes[j]`. `Some(None)`: `UPPER` (`-u`) blocked by a local.
    pub scope: Option<Option<usize>>,
    pub missing_upper: bool,
}

impl Shell {
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.get(name)
    }

    pub fn param_mut(&mut self, name: &str) -> Option<&mut Param> {
        self.params.get_mut(name)
    }

    pub fn scalar(&self, name: &str) -> Option<&str> {
        match &self.params.get(name)?.value {
            Value::Scalar(s) => Some(s),
            _ => None,
        }
    }

    pub fn array(&self, name: &str) -> Option<&Vec<String>> {
        match &self.params.get(name)?.value {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn assoc(&self, name: &str) -> Option<&BTreeMap<String, String>> {
        match &self.params.get(name)?.value {
            Value::Assoc(m) => Some(m),
            _ => None,
        }
    }

    pub fn assoc_mut(&mut self, name: &str) -> Option<&mut BTreeMap<String, String>> {
        match &mut self.params.get_mut(name)?.value {
            Value::Assoc(m) => Some(m),
            _ => None,
        }
    }

    /// The associative array `name`, created (replacing any other kind of
    /// value, keeping attributes) if needed.
    pub fn assoc_entry(&mut self, name: &str) -> &mut BTreeMap<String, String> {
        let p = self
            .params
            .entry(name.to_string())
            .or_insert_with(|| Param::with(Value::Assoc(BTreeMap::new())));
        if !p.is_assoc() {
            p.value = Value::Assoc(BTreeMap::new());
        }
        match &mut p.value {
            Value::Assoc(m) => m,
            _ => unreachable!(),
        }
    }

    /// Returns the chain of `Param` definitions for `name` from the visible
    /// one (`None`) outward through `local_scopes` (`Some(j)`).
    pub fn param_chain<'a>(&'a self, name: &str) -> Vec<(Option<usize>, &'a Param)> {
        let mut chain = Vec::new();
        if let Some(p) = self.params.get(name) {
            chain.push((None, p));
            for j in (0..self.local_scopes.len()).rev() {
                match self.local_scopes[j].get(name) {
                    Some(Some(old)) => chain.push((Some(j), old)),
                    Some(None) => {
                        if self
                            .private_stash
                            .iter()
                            .any(|(_, k, sp)| k == name && sp.level == j + 1)
                        {
                            continue;
                        }
                        break;
                    }
                    None => {}
                }
            }
        }
        chain
    }

    fn upscope_in_chain<'a>(
        chain: &[(Option<usize>, &'a Param)],
        ref_p: &Param,
    ) -> Option<(Option<usize>, &'a Param)> {
        if ref_p.attrs & UPPER != 0 {
            if ref_p.level == 0 {
                return None;
            }
            return chain.iter().find(|(_, p)| p.level < ref_p.level).copied();
        }
        if chain.is_empty() {
            return None;
        }
        let base = ref_p.ref_level.unwrap_or(0);
        let mut k = 0;
        while chain.get(k + 1).is_some_and(|(_, old)| old.level >= base) {
            k += 1;
        }
        Some(chain[k])
    }

    /// Resolves `name` through namerefs, honoring each link's bound scope
    /// (`ref_level`) and `UPPER` (`-u`).
    pub fn resolve_ref_target(&self, name: &str) -> ResolvedRef {
        let mut cur = name.to_string();
        let mut cur_loc: Option<usize> = None;
        let mut cur_p = self.params.get(name);
        for _ in 0..64 {
            match cur_p {
                Some(p) if p.attrs & NAMEREF != 0 && p.attrs & UNSET == 0 => {
                    let Value::Scalar(target) = &p.value else {
                        return ResolvedRef {
                            name: cur,
                            scope: cur_loc.map(Some),
                            missing_upper: false,
                        };
                    };
                    if target.is_empty() {
                        return ResolvedRef {
                            name: cur,
                            scope: cur_loc.map(Some),
                            missing_upper: false,
                        };
                    }
                    let base = target.split('[').next().unwrap_or(target);
                    let chain = self.param_chain(base);
                    match Self::upscope_in_chain(&chain, p) {
                        Some((next_loc, next_p)) => {
                            let cur_base = cur.split('[').next().unwrap_or(&cur);
                            if base == cur_base && next_loc == cur_loc && next_p.level == p.level {
                                return ResolvedRef {
                                    name: cur,
                                    scope: cur_loc.map(Some),
                                    missing_upper: false,
                                };
                            }
                            if next_p.attrs & UNSET != 0 {
                                return ResolvedRef {
                                    name: target.clone(),
                                    scope: next_loc.map(Some),
                                    missing_upper: false,
                                };
                            }
                            cur = target.clone();
                            cur_loc = next_loc;
                            cur_p = Some(next_p);
                        }
                        None => {
                            let missing_upper = p.attrs & UPPER != 0 && !chain.is_empty();
                            return ResolvedRef {
                                name: target.clone(),
                                scope: if missing_upper { Some(None) } else { None },
                                missing_upper,
                            };
                        }
                    }
                }
                _ => {
                    return ResolvedRef {
                        name: cur,
                        scope: cur_loc.map(Some),
                        missing_upper: false,
                    };
                }
            }
        }
        ResolvedRef {
            name: cur,
            scope: cur_loc.map(Some),
            missing_upper: false,
        }
    }

    /// Checks whether pointing nameref `(ref_name, ref_lvl)` at `first_target`
    /// with `(first_bound, upper)` forms a self-reference cycle.
    pub fn is_ref_cycle_from(
        &self,
        ref_name: &str,
        ref_lvl: usize,
        first_target: &str,
        first_bound: Option<usize>,
        upper: bool,
    ) -> bool {
        let mut probe = Param::scalar(first_target);
        probe.level = ref_lvl;
        probe.ref_level = first_bound;
        probe.attrs = NAMEREF | if upper { UPPER } else { 0 };
        let mut cur_name = first_target.to_string();
        let chain = self.param_chain(&cur_name);
        let Some((mut cur_loc, mut cur_p)) = Self::upscope_in_chain(&chain, &probe) else {
            return false;
        };
        for _ in 0..64 {
            let cur_real_lvl = match cur_loc {
                Some(j) => self.local_scopes[j]
                    .get(&cur_name)
                    .and_then(|o| o.as_ref())
                    .map_or(cur_p.level, |p| p.level),
                None => cur_p.level,
            };
            if cur_name == ref_name && cur_real_lvl == ref_lvl {
                return true;
            }
            if cur_p.attrs & NAMEREF == 0 || cur_p.attrs & UNSET != 0 {
                return false;
            }
            let Value::Scalar(t) = &cur_p.value else {
                return false;
            };
            if t.is_empty() {
                return false;
            }
            let base = t.split('[').next().unwrap_or(t).to_string();
            let next_chain = self.param_chain(&base);
            let Some((next_loc, next_p)) = Self::upscope_in_chain(&next_chain, cur_p) else {
                return false;
            };
            cur_name = base;
            cur_loc = next_loc;
            cur_p = next_p;
        }
        true
    }

    /// Follows namerefs (`typeset -n`) from `name` to the parameter they
    /// finally refer to. The result may carry a subscript (`arr[2]`).
    pub fn resolve_name(&self, name: &str) -> String {
        self.resolve_ref_target(name).name
    }

    pub fn has_param(&self, name: &str) -> bool {
        self.params.contains_key(name)
    }

    /// Stores a value without attribute processing or readonly checks,
    /// keeping the parameter's attributes, and updating a tied partner.
    pub fn store(&mut self, name: &str, value: Value) {
        let p = self
            .params
            .entry(name.to_string())
            .or_insert_with(|| Param::with(Value::Scalar(String::new())));
        p.value = value;
        p.attrs &= !UNSET;
        self.sync_tie(name);
    }

    pub fn remove_param(&mut self, name: &str) -> Option<Param> {
        let p = self.params.remove(name)?;
        if matches!(name, "PATH" | "path") {
            self.cmd_hash.clear();
        }
        // Unsetting one side of a tie unsets the other (zsh unties them).
        if let Some((other, _)) = &p.tie {
            if let Some(o) = self.params.get_mut(other) {
                o.tie = None;
            }
        }
        Some(p)
    }

    /// Re-derives the tied partner of `name` from its value.
    pub fn sync_tie(&mut self, name: &str) {
        if matches!(name, "PATH" | "path") {
            self.cmd_hash.clear();
        }
        if crate::zle::params::is_linked(name) {
            crate::zle::params::reconcile(self, name);
            return;
        }
        let Some(p) = self.params.get(name) else {
            return;
        };
        let Some((other, sep)) = p.tie.clone() else {
            return;
        };
        let (value, my_unique) = (p.value.clone(), p.attrs & UNIQUE != 0);
        let unique = my_unique
            || self
                .tie_partner(name, &other)
                .is_some_and(|o| o.attrs & UNIQUE != 0);
        let dedup = |mut a: Vec<String>| {
            if unique {
                let mut seen = std::collections::HashSet::new();
                a.retain(|x| seen.insert(x.clone()));
            }
            a
        };
        let (mine, derived) = match &value {
            Value::Scalar(s) => {
                let a = dedup(split_tied(s, &sep));
                (Value::Scalar(a.join(&sep)), Value::Array(a))
            }
            Value::Array(a) => {
                let a = dedup(a.clone());
                (Value::Array(a.clone()), Value::Scalar(a.join(&sep)))
            }
            Value::Assoc(_) => return,
        };
        if let Some(me) = self.params.get_mut(name) {
            me.value = mine;
        }
        if let Some(o) = self.tie_partner(name, &other) {
            o.value = derived;
            o.attrs &= !UNSET;
        }
    }

    // The parameter `name` is tied to: `other`, or, when a local hides it,
    // the one that local saved (zsh ties by reference, not by name).
    fn tie_partner(&mut self, name: &str, other: &str) -> Option<&mut Param> {
        let points_back = |o: &Param| o.tie.as_ref().is_some_and(|t| t.0 == name);
        if self.params.get(other).is_none_or(points_back) {
            return self.params.get_mut(other);
        }
        self.local_scopes.iter_mut().rev().find_map(|s| {
            s.get_mut(other)
                .and_then(Option::as_mut)
                .filter(|o| points_back(o))
        })
    }

    /// Started as sh or ksh, zsh has no special arrays tied to the colon
    /// lists (`$path` for `$PATH` and so on).
    pub fn drop_default_ties(&mut self) {
        for (scalar, array) in DEFAULT_TIES {
            self.params.remove(*array);
            if let Some(p) = self.params.get_mut(*scalar) {
                p.tie = None;
            }
        }
    }

    /// Ties scalar `scalar` and array `array` with separator `sep`,
    /// keeping the scalar's current value if it has one.
    pub fn tie(&mut self, scalar: &str, array: &str, sep: &str) {
        let svalue = self.scalar(scalar).map(|s| s.to_string());
        let avalue = self.array(array).cloned();
        let s_attrs = self.params.get(scalar).map(|p| p.attrs).unwrap_or(0);
        let a_attrs = self.params.get(array).map(|p| p.attrs).unwrap_or(0);
        let (sv, av) = match (svalue, avalue) {
            (Some(s), _) => (s.clone(), split_tied(&s, sep)),
            (None, Some(a)) => (a.join(sep), a),
            (None, None) => (String::new(), Vec::new()),
        };
        let mut sp = Param::scalar(sv);
        sp.attrs = s_attrs;
        sp.tie = Some((array.to_string(), sep.to_string()));
        let mut ap = Param::with(Value::Array(av));
        ap.attrs = a_attrs;
        ap.tie = Some((scalar.to_string(), sep.to_string()));
        self.params.insert(scalar.to_string(), sp);
        self.params.insert(array.to_string(), ap);
    }

    /// Makes `name` local to the innermost function scope: saves its
    /// current state (and its tied partner's) to restore when the
    /// function returns, and replaces it with an empty scalar at this
    /// level. Already local here: nothing to do. False outside functions.
    pub fn make_local(&mut self, name: &str) -> bool {
        let depth = self.local_scopes.len();
        if depth == 0 {
            return false;
        }
        if self.params.get(name).is_some_and(|p| p.level == depth) {
            return true;
        }
        let prev = self.params.get(name).cloned();
        // A special tied pair (PATH/path) is localized together; a pair
        // from `typeset -T` keeps the other side, still tied to the hidden
        // parameter.
        let special = DEFAULT_TIES.iter().any(|(s, a)| *s == name || *a == name);
        let partner = prev
            .as_ref()
            .and_then(|p| p.tie.as_ref())
            .filter(|_| special)
            .map(|(o, _)| (o.clone(), self.params.get(o).cloned()));
        let Some(scope) = self.local_scopes.last_mut() else {
            return false;
        };
        scope.entry(name.to_string()).or_insert(prev);
        let mut fresh = Param::scalar("");
        fresh.level = depth;
        if let Some((o, op)) = partner {
            // Both sides start empty, still special and tied.
            let sep = prev_sep(&op, name);
            scope.entry(o.clone()).or_insert(op);
            let array_side = DEFAULT_TIES.iter().any(|(_, a)| *a == name);
            let (scalar, array) = if array_side {
                (o.as_str(), name)
            } else {
                (name, o.as_str())
            };
            let mut sp = Param::scalar("");
            sp.tie = Some((array.to_string(), sep.clone()));
            let mut ap = Param::with(Value::Array(Vec::new()));
            ap.tie = Some((scalar.to_string(), sep));
            for p in [&mut sp, &mut ap] {
                p.level = depth;
                p.attrs = SPECIAL;
            }
            self.params.insert(scalar.to_string(), sp);
            self.params.insert(array.to_string(), ap);
            return true;
        }
        self.params.insert(name.to_string(), fresh);
        true
    }

    pub fn is_local_here(&self, name: &str) -> bool {
        self.local_scopes
            .last()
            .is_some_and(|s| s.contains_key(name))
    }

    /// The scope holding the newest hidden `name` at or below `level`:
    /// Some(Some(j)) found in scope j, Some(None) there is none, None
    /// when the visible one already qualifies.
    pub fn hidden_scope(&self, name: &str, level: usize) -> Option<Option<usize>> {
        if self.params.get(name).is_none_or(|p| p.level <= level) {
            return None;
        }
        for j in (0..self.local_scopes.len()).rev() {
            match self.local_scopes[j].get(name) {
                Some(Some(p)) if p.level <= level => return Some(Some(j)),
                // Before this local there was none.
                Some(None) => return Some(None),
                _ => {}
            }
        }
        Some(None)
    }

    /// The level of the `name` a new reference made at `level` binds to:
    /// the visible one, or with `upper` the nearest one below `level`.
    pub fn bind_level(&self, name: &str, level: usize, upper: bool) -> Option<usize> {
        let visible = self.params.get(name).map(|p| p.level);
        if !upper {
            return visible;
        }
        if visible.is_some_and(|v| v < level) {
            return visible;
        }
        (0..self.local_scopes.len())
            .rev()
            .find_map(|j| match self.local_scopes[j].get(name) {
                Some(Some(p)) if p.level < level => Some(p.level),
                _ => None,
            })
    }

    pub fn push_scope(&mut self) {
        self.push_scope_for(false);
    }

    /// Enters a scope: a function call when `function` (zsh's
    /// wrap_private), which hides every private parameter from the code it
    /// runs; otherwise a nofork substitution, which still sees its
    /// function's privates but not those declared in other inner scopes.
    pub fn push_scope_for(&mut self, function: bool) {
        let depth = self.local_scopes.len();
        let base = self.private_base;
        let hide: Vec<String> = self
            .params
            .iter()
            .filter(|(_, p)| {
                p.attrs & PRIVATE != 0
                    && p.attrs & PRIVATE_HIDDEN == 0
                    && (function || p.level > base)
            })
            .map(|(n, _)| n.clone())
            .collect();
        for name in hide {
            let p = self.params.remove(&name).unwrap();
            let under = self
                .local_scopes
                .get_mut(p.level.wrapping_sub(1))
                .and_then(|s| s.get_mut(&name))
                .and_then(Option::take);
            // Nothing beneath: the name stays taken, so assigning to it
            // fails as in zsh rather than creating a global.
            let shown = under.unwrap_or_else(|| {
                let mut h = Param::with(Value::Scalar(String::new()));
                h.attrs = READONLY | UNSET | PRIVATE_HIDDEN;
                h
            });
            self.params.insert(name.clone(), shown);
            self.private_stash.push((depth, name, p));
        }
        self.local_scopes.push(HashMap::default());
        if function {
            self.private_frames.push((depth, base));
            self.private_base = depth + 1;
        }
    }

    pub fn pop_scope(&mut self) -> (bool, Vec<String>) {
        let Some(scope) = self.local_scopes.pop() else {
            return (false, Vec::new());
        };
        let mut cursor_form_changed = false;
        for (name, prev) in scope {
            if name == "CURSOR_FORM" {
                cursor_form_changed = true;
            }
            if matches!(name.as_str(), "PATH" | "path") {
                self.cmd_hash.clear();
            }
            match prev {
                Some(p) => {
                    self.params.insert(name, p);
                }
                None => {
                    self.params.remove(&name);
                }
            }
        }
        let depth = self.local_scopes.len();
        if let Some(f) = self.private_frames.pop_if(|f| f.0 == depth) {
            self.private_base = f.1;
        }
        // Back where they are visible: hidden private parameters return,
        // over whatever the inner code left in their place.
        while self.private_stash.last().is_some_and(|e| e.0 == depth) {
            let (_, name, p) = self.private_stash.pop().unwrap();
            if name == "CURSOR_FORM" {
                cursor_form_changed = true;
            }
            let under = self
                .params
                .remove(&name)
                .filter(|u| u.attrs & PRIVATE_HIDDEN == 0);
            if let Some(scope) = self.local_scopes.get_mut(p.level.wrapping_sub(1)) {
                scope.insert(name.clone(), under);
            }
            self.params.insert(name, p);
        }
        // Rebind namerefs whose target scope has ended (zsh's scoperefs).
        struct ReboundRef {
            loc: Option<usize>,
            name: String,
            lvl: usize,
            base: String,
            bound: Option<usize>,
        }
        let mut rebound: Vec<ReboundRef> = Vec::new();
        let rebind_one =
            |s: &Shell, name: &str, p: &mut Param| -> Option<(usize, String, Option<usize>)> {
                if p.attrs & NAMEREF == 0 || p.attrs & UNSET != 0 || p.attrs & UPPER != 0 {
                    return None;
                }
                if p.ref_level.is_none_or(|b| b <= depth) {
                    return None;
                }
                let Value::Scalar(target) = &p.value else {
                    return None;
                };
                let base = target.split('[').next().unwrap_or(target).to_string();
                let bound = if base == name {
                    s.bind_level(&base, p.level, true).or(Some(0))
                } else {
                    s.params.get(&base).map(|tp| tp.level).or(Some(0))
                };
                p.ref_level = bound;
                (!base.is_empty()).then_some((p.level, base, bound))
            };
        // Only the references bound deeper than here: this runs on every
        // return, and most shells have no namerefs at all.
        let stale = |p: &Param| {
            p.attrs & NAMEREF != 0
                && p.attrs & UNSET == 0
                && p.attrs & UPPER == 0
                && p.ref_level.is_some_and(|b| b > depth)
        };
        let visible_keys: Vec<String> = self
            .params
            .iter()
            .filter(|(_, p)| stale(p))
            .map(|(k, _)| k.clone())
            .collect();
        for k in visible_keys {
            if let Some(mut p) = self.params.remove(&k) {
                if let Some((lvl, base, bound)) = rebind_one(self, &k, &mut p) {
                    rebound.push(ReboundRef {
                        loc: None,
                        name: k.clone(),
                        lvl,
                        base,
                        bound,
                    });
                }
                self.params.insert(k, p);
            }
        }
        for j in 0..self.local_scopes.len() {
            let keys: Vec<String> = self.local_scopes[j]
                .iter()
                .filter(|(_, v)| v.as_ref().is_some_and(stale))
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                if let Some(Some(mut p)) = self.local_scopes[j].remove(&k) {
                    if let Some((lvl, base, bound)) = rebind_one(self, &k, &mut p) {
                        rebound.push(ReboundRef {
                            loc: Some(j),
                            name: k.clone(),
                            lvl,
                            base,
                            bound,
                        });
                    }
                    self.local_scopes[j].insert(k, Some(p));
                }
            }
        }
        let mut loop_errs = Vec::new();
        for r in rebound {
            if self.is_ref_cycle_from(&r.name, r.lvl, &r.base, r.bound, false) {
                let clear = |p: &mut Param| {
                    p.attrs |= UNSET;
                    p.attrs &= !DECLARED;
                    p.value = Value::Scalar(String::new());
                    p.ref_level = None;
                };
                match r.loc {
                    None => {
                        if let Some(p) = self.params.get_mut(&r.name) {
                            clear(p);
                        }
                    }
                    Some(j) => {
                        if let Some(Some(p)) = self.local_scopes[j].get_mut(&r.name) {
                            clear(p);
                        }
                    }
                }
                loop_errs.push(r.base);
            }
        }
        (cursor_form_changed, loop_errs)
    }
}

// The join string of a tied pair, from the partner's tie back to `name`.
fn prev_sep(partner: &Option<Param>, name: &str) -> String {
    partner
        .as_ref()
        .and_then(|p| p.tie.as_ref())
        .filter(|t| t.0 == name)
        .map_or_else(|| ":".to_string(), |t| t.1.clone())
}
