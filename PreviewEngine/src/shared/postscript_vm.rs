// Pitex-authored PostScript VM, following Adobe PLRM §§3.3, 3.7.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::{Dict, Graphics, Value};
use std::{
    cell::{Ref, RefCell, RefMut},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Unlimited,
    ReadOnly,
    ExecuteOnly,
    None,
}
impl Access {
    pub fn readable(self) -> bool {
        matches!(self, Self::Unlimited | Self::ReadOnly)
    }
    pub fn writable(self) -> bool {
        self == Self::Unlimited
    }
    pub fn executable(self) -> bool {
        self != Self::None
    }
    fn restrict(self, next: Self) -> Result<Self, String> {
        if (next.readable() && !self.readable())
            || (next.writable() && !self.writable())
            || (next.executable() && !self.executable())
        {
            return Err("invalidaccess: cannot increase access".into());
        }
        Ok(next)
    }
}
#[derive(Clone, Debug)]
pub(super) struct Sequence<T> {
    pub data: Rc<RefCell<Vec<T>>>,
    start: usize,
    length: usize,
    pub access: Access,
    pub packed: bool,
    /// `cvx` made the string a program; an array says it by being a `Proc`.
    pub executable: bool,
}
impl<T> From<Rc<RefCell<Vec<T>>>> for Sequence<T> {
    fn from(data: Rc<RefCell<Vec<T>>>) -> Self {
        let length = data.borrow().len();
        Self {
            data,
            start: 0,
            length,
            access: Access::Unlimited,
            packed: false,
            executable: false,
        }
    }
}
impl<T> From<Vec<T>> for Sequence<T> {
    fn from(data: Vec<T>) -> Self {
        Rc::new(RefCell::new(data)).into()
    }
}
impl<T> Sequence<T> {
    pub fn borrow(&self) -> Ref<'_, [T]> {
        Ref::map(self.data.borrow(), |data| {
            &data[self.start..self.start + self.length]
        })
    }
    pub fn borrow_mut(&self) -> RefMut<'_, [T]> {
        RefMut::map(self.data.borrow_mut(), |data| {
            &mut data[self.start..self.start + self.length]
        })
    }
    pub fn interval(&self, start: usize, length: usize) -> Result<Self, String>
    where
        T: Clone,
    {
        if start
            .checked_add(length)
            .is_none_or(|end| end > self.length)
        {
            return Err("rangecheck: getinterval".into());
        }
        let mut result = self.clone();
        result.start += start;
        result.length = length;
        Ok(result)
    }
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.data, &other.data)
            && self.start == other.start
            && self.length == other.length
    }
    pub fn read(&self) -> Result<(), String> {
        if self.access.readable() {
            Ok(())
        } else {
            Err("invalidaccess: unreadable sequence".into())
        }
    }
    pub fn write(&self) -> Result<(), String> {
        if self.access.writable() && !self.packed {
            Ok(())
        } else {
            Err("invalidaccess: unwritable sequence".into())
        }
    }
    pub fn restrict(&mut self, access: Access) -> Result<(), String> {
        self.access = self.access.restrict(access)?;
        Ok(())
    }
}
// A file value copies its descriptor attributes while retaining the shared
// stream and cursor. Access reduction on one alias does not restrict another.
#[derive(Clone, Debug)]
pub(super) struct File {
    pub data: Rc<RefCell<(Vec<u8>, usize)>>,
    pub access: Access,
    pub executable: bool,
}
impl From<Rc<RefCell<(Vec<u8>, usize)>>> for File {
    fn from(data: Rc<RefCell<(Vec<u8>, usize)>>) -> Self {
        Self {
            data,
            access: Access::ReadOnly,
            executable: false,
        }
    }
}
impl std::ops::Deref for File {
    type Target = Rc<RefCell<(Vec<u8>, usize)>>;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}
impl File {
    fn restrict(&mut self, access: Access) -> Result<(), String> {
        self.access = self.access.restrict(access)?;
        Ok(())
    }
}

type Key = (u8, usize);
#[derive(Clone)]
enum Storage {
    /// These two may contain others. The VM is always the last to let them go, one
    /// by one: dropping a long chain as a whole would overflow the native stack.
    Array(Rc<RefCell<Vec<Value>>>),
    Dict(Dict),
    String(Weak<RefCell<Vec<u8>>>),
    File(Weak<RefCell<(Vec<u8>, usize)>>),
    State(Weak<RefCell<Graphics>>),
}
impl Storage {
    /// Bytes the object holds, or None when it is gone.
    fn weight(&self) -> Option<usize> {
        const VALUE: usize = std::mem::size_of::<Value>();
        Some(OVERHEAD + match self {
            Self::Array(a) => a.borrow().iter().map(|v| VALUE + long_name(v)).sum(),
            Self::Dict(d) => d.borrow().iter().map(|(key, v)| OVERHEAD.max(key.len()) + long_name(v)).sum(),
            Self::String(s) => s.upgrade()?.borrow().len(),
            Self::File(f) => f.upgrade()?.borrow().0.len(),
            Self::State(s) => s.upgrade()?.borrow().weight(),
        })
    }
    /// Does nothing but the VM refer to it?
    fn dead(&self) -> bool {
        match self {
            Self::Array(a) => Rc::strong_count(a) == 1,
            Self::Dict(d) => Rc::strong_count(d) == 1,
            _ => self.weight().is_none(),
        }
    }
    /// Empty an array or a dictionary.
    fn take(&self) -> Vec<Value> {
        match self {
            Self::Array(a) => a.take(),
            Self::Dict(d) => d.take().into_values().collect(),
            _ => vec![],
        }
    }
}
/// What a name takes beside its value. A string of any length can become one.
pub(super) fn long_name(value: &Value) -> usize {
    match value {
        Value::Name(name) | Value::Word(name) if name.len() > 64 => name.len(),
        _ => 0,
    }
}
/// About what an object, or an entry of a dictionary, costs besides its data.
const OVERHEAD: usize = 128;
/// New bytes between two looks at what is still alive.
const COLLECT_EVERY: usize = 64 * 1024 * 1024;
#[derive(Clone)]
struct Object {
    storage: Storage,
    birth: u64,
    global: bool,
    access: Access,
    /// The last save that kept the contents.
    kept: u64,
}
/// What an object was like at the time of a save.
struct Contents {
    key: Key,
    access: Access,
    values: Values,
}
enum Values {
    Array(Rc<RefCell<Vec<Value>>>, Vec<Value>),
    Dict(Dict, BTreeMap<String, Value>),
}
struct Save {
    id: u64,
    epoch: u64,
    /// Of the older objects that have changed since.
    contents: Vec<Contents>,
    graphics: Graphics,
    saved: Vec<Graphics>,
    global: bool,
    packing: bool,
    weight: usize,
    /// Encloses a whole figure: restores global objects, too.
    job: bool,
}
#[derive(Default)]
pub(super) struct Vm {
    objects: BTreeMap<Key, Object>,
    epoch: u64,
    next_save: u64,
    saves: Vec<Save>,
    pub global: bool,
    pub packing: bool,
    pub unreadable_dicts: bool,
    /// Bytes allocated since the last `collect`.
    pub allocated: usize,
    /// Addresses that were found in `objects` lately; the interpreter asks again and again.
    recent: [usize; 32],
}
/// Objects may contain each other; nothing would free them after the interpreter is gone.
impl Drop for Vm {
    fn drop(&mut self) {
        for object in self.objects.values() {
            object.storage.take();
        }
    }
}
impl Vm {
    pub fn full(&self) -> bool {
        self.allocated > COLLECT_EVERY
    }
    /// Drop dead objects; the bytes of the living ones and of `other`.
    pub fn collect(&mut self, other: usize) -> usize {
        let dead = self.objects.iter().filter(|(_, object)| object.storage.dead());
        let mut dead = dead.map(|(key, _)| *key).collect::<Vec<_>>();
        while let Some(key) = dead.pop() {
            let Some(object) = self.objects.remove(&key) else { continue };
            for value in object.storage.take() {
                // What only this object held is next.
                let Some(key) = Self::key(&value) else { continue };
                drop(value);
                if self.objects.get(&key).is_some_and(|object| object.storage.dead()) {
                    dead.push(key);
                }
            }
        }
        let alive = other
            + self.saves.iter().map(|save| save.weight).sum::<usize>()
            + self.objects.values().filter_map(|object| object.storage.weight()).sum::<usize>();
        self.allocated = 0;
        self.recent = [0; 32];
        alive
    }
    pub fn saves(&self) -> usize {
        self.saves.len()
    }
    pub fn forget_saves(&mut self, count: usize) {
        self.saves.truncate(count);
    }
    pub fn key(value: &Value) -> Option<Key> {
        Some(match value {
            Value::Array(a) | Value::Proc(a) => (0, Rc::as_ptr(&a.data) as usize),
            Value::Dict(d) => (1, Rc::as_ptr(d) as usize),
            Value::String(s) => (2, Rc::as_ptr(&s.data) as usize),
            Value::File(f) => (3, Rc::as_ptr(&f.data) as usize),
            Value::State(s) => (4, Rc::as_ptr(s) as usize),
            _ => return None,
        })
    }
    pub fn contains(&self, value: &Value) -> bool {
        Self::key(value).is_some_and(|key| self.objects.contains_key(&key))
    }
    pub fn track(&mut self, value: &Value) {
        let Some(key) = Self::key(value) else {
            self.allocated += long_name(value);
            return;
        };
        let recent = &mut self.recent[key.1 / 32 % 32];
        if *recent == key.1 {
            return;
        }
        *recent = key.1;
        if self.objects.contains_key(&key) {
            return;
        }
        let mut visited = BTreeSet::new();
        let mut stack = vec![value.clone()];
        while let Some(current) = stack.pop() {
            let Some(key) = Self::key(&current) else {
                continue;
            };
            if !visited.insert(key) || self.objects.contains_key(&key) {
                continue;
            }
            self.epoch += 1;
            let storage = match &current {
                Value::Array(a) | Value::Proc(a) => Storage::Array(a.data.clone()),
                Value::Dict(d) => Storage::Dict(d.clone()),
                Value::String(s) => Storage::String(Rc::downgrade(&s.data)),
                Value::File(f) => Storage::File(Rc::downgrade(&f.data)),
                Value::State(s) => Storage::State(Rc::downgrade(s)),
                _ => unreachable!(),
            };
            self.allocated += storage.weight().unwrap_or(0);
            self.objects.insert(
                key,
                Object {
                    storage,
                    birth: self.epoch,
                    global: self.global,
                    access: if matches!(&current, Value::File(_)) {
                        Access::ReadOnly
                    } else {
                        Access::Unlimited
                    },
                    kept: 0,
                },
            );
            match &current {
                Value::Array(a) | Value::Proc(a) => {
                    stack.extend(a.borrow().iter().cloned());
                }
                Value::Dict(d) => {
                    stack.extend(d.borrow().values().cloned());
                }
                _ => {}
            }
        }
    }
    pub fn set_space(&mut self, value: &Value, global: bool) {
        self.track(value);
        if let Some(object) = Self::key(value).and_then(|key| self.objects.get_mut(&key)) {
            object.global = global;
        }
    }
    pub fn global(&self, value: &Value) -> bool {
        Self::key(value)
            .map(|key| self.objects.get(&key).is_some_and(|object| object.global))
            .unwrap_or(!matches!(value, Value::Save(_)))
    }
    fn access(&self, value: &Value) -> Access {
        match value {
            Value::Array(a) | Value::Proc(a) => a.access,
            Value::String(s) => s.access,
            Value::File(f) => f.access,
            _ => Self::key(value)
                .and_then(|key| self.objects.get(&key))
                .map(|object| object.access)
                .unwrap_or(Access::Unlimited),
        }
    }
    pub fn read(&self, value: &Value) -> Result<(), String> {
        if self.access(value).readable() {
            Ok(())
        } else {
            Err("invalidaccess: unreadable object".into())
        }
    }
    pub fn write(&self, value: &Value) -> Result<(), String> {
        if !self.access(value).writable()
            || matches!(value,Value::Array(a)|Value::Proc(a) if a.packed)
        {
            Err("invalidaccess: unwritable object".into())
        } else {
            Ok(())
        }
    }
    pub fn execute(&self, value: &Value) -> Result<(), String> {
        if self.access(value).executable() {
            Ok(())
        } else {
            Err("invalidaccess: executable object".into())
        }
    }
    pub fn rcheck(&self, value: &Value) -> bool {
        self.access(value).readable()
    }
    pub fn wcheck(&self, value: &Value) -> bool {
        self.write(value).is_ok()
    }
    pub fn restrict(&mut self, value: &mut Value, access: Access) -> Result<(), String> {
        self.track(value);
        match value {
            Value::Array(a) | Value::Proc(a) => a.restrict(access),
            Value::String(s) => s.restrict(access),
            Value::File(f) => f.restrict(access),
            Value::Dict(_) => {
                if access == Access::ExecuteOnly && matches!(value, Value::Dict(_)) {
                    return Err("typecheck: executeonly dictionary".into());
                }
                let object = &self.objects[&Self::key(value).unwrap()];
                let access = object.access.restrict(access)?;
                self.touch(value);
                if let Some(object) = Self::key(value).and_then(|key| self.objects.get_mut(&key)) {
                    object.access = access;
                }
                self.unreadable_dicts |= !access.readable();
                Ok(())
            }
            _ => Err("typecheck: access attribute".into()),
        }
    }
    fn container_depth(
        value: &Value,
        limit: usize,
        active: &mut BTreeSet<Key>,
        memo: &mut BTreeMap<Key, usize>,
    ) -> Result<usize, ()> {
        let holds = |v: &Value| matches!(v, Value::Array(_) | Value::Proc(_) | Value::Dict(_));
        match value {
            // Most arrays hold numbers only, as the points of a solid do.
            Value::Array(a) | Value::Proc(a) if limit > 0 && !a.borrow().iter().any(holds) => return Ok(1),
            _ if !holds(value) => return Ok(0),
            _ => {}
        }
        let Some(key) = Self::key(value) else {
            return Ok(0);
        };
        if let Some(&depth) = memo.get(&key) {
            return Ok(depth);
        }
        if !active.insert(key) {
            return Ok(0);
        }
        if active.len() > limit {
            return Err(());
        }
        let mut max_child = 0usize;
        match value {
            Value::Array(a) | Value::Proc(a) => {
                for child in a.borrow().iter() {
                    let d = Self::container_depth(child, limit, active, memo)?;
                    if d > max_child {
                        max_child = d;
                    }
                    if max_child + 1 > limit {
                        active.remove(&key);
                        return Err(());
                    }
                }
            }
            Value::Dict(d) => {
                for child in d.borrow().values() {
                    let d = Self::container_depth(child, limit, active, memo)?;
                    if d > max_child {
                        max_child = d;
                    }
                    if max_child + 1 > limit {
                        active.remove(&key);
                        return Err(());
                    }
                }
            }
            _ => {}
        }
        active.remove(&key);
        let depth = max_child + 1;
        if depth > limit {
            return Err(());
        }
        memo.insert(key, depth);
        Ok(depth)
    }
    pub fn store(&mut self, dest: &Value, value: &Value) -> Result<(), String> {
        if matches!(value, Value::Array(_) | Value::Proc(_) | Value::Dict(_)) {
            const MAX_CONTAINER_DEPTH: usize = 256;
            let mut active = BTreeSet::new();
            let mut memo = BTreeMap::new();
            if Self::container_depth(value, MAX_CONTAINER_DEPTH - 1, &mut active, &mut memo)
                .is_err()
            {
                return Err("limitcheck: container nesting".into());
            }
        }
        self.track(dest);
        self.track(value);
        self.write(dest)?;
        self.touch(dest);
        if matches!(dest, Value::Dict(_)) {
            self.allocated += OVERHEAD;
        }
        if self.global(dest) && !self.global(value) {
            return Err("invalidaccess: local object in global VM".into());
        }
        Ok(())
    }
    /// Keep the contents of an object for `restore`; call it before every change.
    pub fn touch(&mut self, value: &Value) {
        if self.saves.is_empty() {
            return;
        }
        let Some(key) = Self::key(value) else {
            return;
        };
        let Some(object) = self.objects.get_mut(&key) else {
            return;
        };
        let save = if object.global {
            self.saves.iter_mut().rfind(|save| save.job)
        } else {
            self.saves.last_mut()
        };
        let Some(save) = save.filter(|save| object.birth <= save.epoch && object.kept != save.id) else {
            return;
        };
        let values = match value {
            Value::Array(a) | Value::Proc(a) => Values::Array(a.data.clone(), a.data.borrow().clone()),
            Value::Dict(d) => Values::Dict(d.clone(), d.borrow().clone()),
            _ => return,
        };
        object.kept = save.id;
        let weight = object.storage.weight().unwrap_or(0);
        save.weight += weight;
        self.allocated += weight;
        save.contents.push(Contents { key, access: object.access, values });
    }
    fn undo(objects: &mut BTreeMap<Key, Object>, contents: Vec<Contents>) {
        for Contents { key, access, values } in contents.into_iter().rev() {
            match values {
                Values::Array(data, values) => *data.borrow_mut() = values,
                Values::Dict(data, values) => *data.borrow_mut() = values,
            }
            if let Some(object) = objects.get_mut(&key) {
                object.access = access;
                object.kept = 0;
            }
        }
    }
    pub fn graphics_floor(&self) -> usize {
        self.saves
            .last()
            .map(|save| save.saved.len() + 1)
            .unwrap_or(0)
    }
    pub fn save(&mut self, graphics: &Graphics, saved: &[Graphics], job: bool) -> u64 {
        self.next_save += 1;
        let weight = graphics.weight() + saved.iter().map(Graphics::weight).sum::<usize>();
        self.allocated += weight;
        self.saves.push(Save {
            id: self.next_save,
            epoch: self.epoch,
            contents: Vec::new(),
            graphics: graphics.clone(),
            saved: saved.to_vec(),
            global: self.global,
            packing: self.packing,
            weight,
            job,
        });
        self.next_save
    }
    pub fn restore(
        &mut self,
        id: u64,
        roots: &[Value],
    ) -> Result<(Graphics, Vec<Graphics>), String> {
        let position = self
            .saves
            .iter()
            .position(|save| save.id == id)
            .ok_or("invalidrestore: unknown save")?;
        let epoch = self.saves[position].epoch;
        for value in roots {
            if matches!(value,Value::Save(other) if *other>id) {
                return Err("invalidrestore: newer save object remains on a stack".into());
            }
            if let Some(object) = Self::key(value).and_then(|key| self.objects.get(&key)) {
                if !object.global && object.birth > epoch {
                    return Err("invalidrestore: newer local object remains on a stack".into());
                }
            }
        }
        // From the newest save back to this one, so that the oldest contents stay.
        for save in self.saves.drain(position + 1..).rev() {
            Self::undo(&mut self.objects, save.contents);
        }
        let save = self.saves.pop().unwrap();
        Self::undo(&mut self.objects, save.contents);
        self.global = save.global;
        self.packing = save.packing;
        Ok((save.graphics, save.saved))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Interpreter;
    use super::*;
    fn oracle(source: &str) -> Vec<bool> {
        let program = format!("{} {{ == }} forall", source);
        let output = std::process::Command::new("gs")
            .args(["-q", "-dNODISPLAY", "-dBATCH", "-c", &program])
            .output()
            .expect("Ghostscript regression oracle");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| match line {
                "true" => true,
                "false" => false,
                other => panic!("unexpected oracle {other}"),
            })
            .collect()
    }
    fn compare(source: &str) {
        let expected = oracle(source);
        assert!(!expected.is_empty());
        assert!(expected.iter().all(|v| *v), "oracle fixture is not valid");
        let mut interpreter = Interpreter::new();
        interpreter.budget = 100000;
        interpreter.execute_bytes(source.as_bytes()).unwrap();
        let Value::Array(values) = interpreter.pop().unwrap() else {
            panic!("missing boolean array")
        };
        let observed = values
            .borrow()
            .iter()
            .map(|v| v.boolean().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(observed, expected);
        assert!(interpreter.stack.is_empty());
    }
    #[test]
    fn oracle_local_vm_aliases_and_string_exception() {
        compare(
            r"/a [10 20] def /alias a def /slice a 1 1 getinterval def /d << /n 7 >> def /str (abc) def /ss str 0 1 getinterval def /s save def a 0 99 put slice 0 88 put d /n 8 put ss 0 90 put /temporary 123 def s restore [a 0 get 10 eq alias 0 get 10 eq slice 0 get 20 eq d /n get 7 eq str 0 get 90 eq /temporary where {pop false} {true} ifelse]",
        );
    }
    #[test]
    fn oracle_nested_saves_and_opaque_tokens() {
        compare(
            r"/a [1 2] def /outer save def a 0 3 put /inner save def a 1 4 put inner restore /middle a 0 get 3 eq a 1 get 2 eq and def outer restore [a 0 get 1 eq a 1 get 2 eq save dup type /savetype eq exch restore]",
        );
    }
    #[test]
    fn oracle_global_vm_survives_restore() {
        compare(
            r"true setglobal /g [1] def false setglobal /a [2] def /s save def g 0 9 put a 0 8 put true setglobal s restore [g 0 get 9 eq a 0 get 2 eq g gcheck a gcheck not globaldict gcheck userdict gcheck not currentglobal not]",
        );
    }
    #[test]
    fn oracle_descriptor_and_dictionary_access() {
        compare(
            r"/a [1] def /ro a readonly def /d 2 dict def /alias d def d readonly pop /none (abc) noaccess def /p {1} executeonly def [a wcheck ro wcheck not ro rcheck alias wcheck not d rcheck none rcheck not none wcheck not /p load rcheck not p 1 eq true setglobal (41>) /ASCIIHexDecode filter dup gcheck exch dup wcheck not exch rcheck false setglobal]",
        );
    }
    #[test]
    fn oracle_file_descriptors_share_cursor_and_preserve_alias_access() {
        compare(
            r"/f (4142>) /ASCIIHexDecode filter def /original f def /blocked f noaccess def [original rcheck blocked rcheck not original wcheck not blocked wcheck not original blocked eq original read {65 eq}{false} ifelse f read {66 eq}{false} ifelse original read false eq]",
        );
        compare(
            r"true setglobal /f (41>) /ASCIIHexDecode filter def false setglobal /blocked f noaccess def [f gcheck blocked gcheck f rcheck blocked rcheck not f readonly rcheck]",
        );
    }
    #[test]
    fn oracle_packing_and_procedure_identity() {
        compare(
            r"true setpacking /packed {1} def false setpacking /p {1 2} def /q /p load def /s save def /p load 0 8 put s restore [/q load 0 get 1 eq /p load cvlit /q load eq /packed load type /packedarraytype eq /packed load wcheck not currentpacking not 1 2 2 packedarray type /packedarraytype eq]",
        );
    }
    #[test]
    fn bounded_invalidaccess_and_invalidrestore_errors() {
        for source in [
            "/s save def [1] s restore",
            "/s save def save s restore pop",
            "/a [1] readonly def a 0 2 put",
            "(abc) noaccess (abc) eq",
            "true setglobal /g 1 array def false setglobal g 0 (local) put",
        ] {
            let program = format!("{{ {} }} stopped ==", source);
            let result = std::process::Command::new("gs")
                .args(["-q", "-dNODISPLAY", "-dBATCH", "-c", &program])
                .output()
                .unwrap();
            assert!(result.status.success());
            assert!(String::from_utf8_lossy(&result.stdout).trim() == "true");
            let mut interpreter = Interpreter::new();
            interpreter.budget = 100000;
            let error = interpreter.execute_bytes(source.as_bytes()).unwrap_err();
            assert!(
                error.starts_with("invalidaccess") || error.starts_with("invalidrestore"),
                "{error}"
            );
        }
    }
    #[test]
    fn save_restores_graphics_but_gsave_preserves_vm() {
        compare(
            r"/a [1] def 0 setgray /s save def .5 setgray a 0 2 put s restore gsave a 0 3 put .8 setgray grestore [currentgray 0 eq a 0 get 3 eq /s save def .5 setgray grestore currentgray 0 eq s restore]",
        );
    }
    #[test]
    fn runtime_container_nesting_is_bounded() {
        let mut i = Interpreter::new();
        let err = i
            .special(
                "pst: /a [0] def 5000 { [ a ] /a exch def } repeat save",
                0.,
                0.,
                |_| None,
            )
            .unwrap_err();
        assert!(err.contains("limitcheck"), "{err}");
    }
}
