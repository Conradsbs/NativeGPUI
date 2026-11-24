use std::ffi::{CStr, c_char, c_int, c_void};
use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_EXTENDED_ALLOW: c_int = 1;
const ACL_EXTENDED_DENY: c_int = 2;
const ACL_READ_DATA: c_int = 1 << 1;
const ACL_WRITE_DATA: c_int = 1 << 2;
const ID_TYPE_GID: c_int = 1;
const SF_RESTRICTED: u32 = 0x0008_0000;

unsafe extern "C" {
    fn acl_get_file(path: *const c_char, kind: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, at: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
    fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
    fn acl_get_permset(entry: *mut c_void, permset: *mut *mut c_void) -> c_int;
    fn acl_get_perm_np(permset: *mut c_void, perm: c_int) -> c_int;
    fn acl_free(object: *mut c_void) -> c_int;
    fn mbr_uuid_to_id(uuid: *const u8, id: *mut libc::id_t, kind: *mut c_int) -> c_int;
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Privilege {
    ReadWrite,
    ReadOnly,
    WriteOnly,
    NoAccess,
    Custom,
}

impl Privilege {
    fn of(read: bool, write: bool) -> Self {
        match (read, write) {
            (true, true) => Self::ReadWrite,
            (true, false) => Self::ReadOnly,
            (false, true) => Self::WriteOnly,
            (false, false) => Self::NoAccess,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Owner,
    Group,
    Everyone,
}

impl Class {
    fn shift(self) -> u32 {
        match self {
            Class::Owner => 6,
            Class::Group => 3,
            Class::Everyone => 0,
        }
    }
}

/// `class` is `None` for an ACL entry; `deny` marks one that takes `privilege` away.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Grant {
    pub name: String,
    pub group: bool,
    pub me: bool,
    pub privilege: Privilege,
    pub class: Option<Class>,
    pub deny: bool,
}

pub fn grants(path: &Path) -> io::Result<Vec<Grant>> {
    let meta = std::fs::metadata(path)?;
    let me = unsafe { libc::getuid() };
    let posix = |class: Class, name: String, group: bool| {
        let bits = meta.mode() >> class.shift();
        Grant {
            me: !group && meta.uid() == me,
            name,
            group,
            privilege: Privilege::of(bits & 4 != 0, bits & 2 != 0),
            class: Some(class),
            deny: false,
        }
    };
    let mut grants = vec![posix(Class::Owner, user_name(meta.uid()), false)];
    grants.extend(acl_grants(path, me));
    grants.push(posix(Class::Group, group_name(meta.gid()), true));
    grants.push(posix(Class::Everyone, "everyone".to_owned(), true));
    Ok(grants)
}

/// Finder reports access to a SIP-restricted item as custom.
pub fn yours(path: &Path) -> Privilege {
    use std::os::macos::fs::MetadataExt as _;
    if std::fs::metadata(path).is_ok_and(|meta| meta.st_flags() & SF_RESTRICTED != 0) {
        return Privilege::Custom;
    }
    let Ok(path) = crate::c_path(path) else {
        return Privilege::NoAccess;
    };
    let can = |mode| unsafe { libc::access(path.as_ptr(), mode) } == 0;
    Privilege::of(can(libc::R_OK), can(libc::W_OK))
}

/// Whether the owner, group and everyone bits alone let this user list `path`. Unlike
/// `access(2)`, the answer ignores macOS privacy protection, which refuses both alike.
pub fn mode_lets_you_list(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let me = unsafe { libc::getuid() };
    if me == 0 {
        return true;
    }
    let class = if meta.uid() == me {
        Class::Owner
    } else if in_group(meta.gid()) {
        Class::Group
    } else {
        Class::Everyone
    };
    let wanted = if meta.is_dir() { 0o5 } else { 0o4 };
    (meta.mode() >> class.shift()) & wanted == wanted
}

pub fn on_network_volume(path: &Path) -> bool {
    let Ok(path) = crate::c_path(path) else {
        return false;
    };
    let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::statfs(path.as_ptr(), &mut volume) } == 0;
    found && volume.f_flags & libc::MNT_LOCAL as u32 == 0
}

fn in_group(gid: libc::gid_t) -> bool {
    if unsafe { libc::getegid() } == gid {
        return true;
    }
    let mut groups = [0 as libc::gid_t; 64];
    let count = unsafe { libc::getgroups(groups.len() as c_int, groups.as_mut_ptr()) };
    groups
        .iter()
        .take(usize::try_from(count).unwrap_or(0))
        .any(|&g| g == gid)
}

pub fn mode(path: &Path) -> io::Result<u32> {
    Ok(std::fs::metadata(path)?.mode() & 0o7777)
}

pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

pub fn set(path: &Path, class: Class, privilege: Privilege) -> io::Result<()> {
    let meta = std::fs::metadata(path)?;
    set_mode(path, with(meta.mode(), meta.is_dir(), class, privilege))
}

/// A folder's search bit follows read or write; a file keeps its own.
fn with(mode: u32, folder: bool, class: Class, privilege: Privilege) -> u32 {
    let (read, write) = match privilege {
        Privilege::ReadWrite => (true, true),
        Privilege::ReadOnly => (true, false),
        Privilege::WriteOnly => (false, true),
        Privilege::NoAccess => (false, false),
        Privilege::Custom => return mode & 0o7777,
    };
    let shift = class.shift();
    let search = if folder {
        read || write
    } else {
        mode >> shift & 1 != 0
    };
    let bits = u32::from(read) << 2 | u32::from(write) << 1 | u32::from(search);
    mode & 0o7777 & !(7 << shift) | bits << shift
}

/// Deepest first, so a folder losing your access is still walked; returns how many changed.
pub fn apply_to_enclosed(folder: &Path) -> io::Result<usize> {
    let from = std::fs::metadata(folder)?.mode();
    let me = unsafe { libc::getuid() };
    let mut owned = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
            }
            if meta.uid() == me && !meta.file_type().is_symlink() {
                owned.push((entry.path(), meta.mode(), meta.is_dir()));
            }
        }
    }
    let mut changed = 0;
    for (path, mode, is_dir) in owned.into_iter().rev() {
        let wanted = if is_dir {
            mode & 0o7000 | from & 0o777
        } else {
            mode & 0o7111 | from & 0o666
        };
        if wanted != mode & 0o7777 && set_mode(&path, wanted).is_ok() {
            changed += 1;
        }
    }
    Ok(changed)
}

fn user_name(uid: libc::uid_t) -> String {
    if uid == 0 {
        return "system".to_owned();
    }
    let user = unsafe { libc::getpwuid(uid).as_ref() };
    name_or(
        user.map_or(std::ptr::null_mut(), |user| user.pw_name),
        "uid",
        uid,
    )
}

fn group_name(gid: libc::gid_t) -> String {
    let group = unsafe { libc::getgrgid(gid).as_ref() };
    name_or(
        group.map_or(std::ptr::null_mut(), |group| group.gr_name),
        "gid",
        gid,
    )
}

fn name_or(name: *const c_char, kind: &str, id: u32) -> String {
    if name.is_null() {
        return format!("{kind} {id}");
    }
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

fn acl_grants(path: &Path, me: libc::uid_t) -> Vec<Grant> {
    let Ok(path) = crate::c_path(path) else {
        return Vec::new();
    };
    let acl = unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return Vec::new();
    }
    let mut grants = Vec::new();
    let mut entry = std::ptr::null_mut();
    let mut at = ACL_FIRST_ENTRY;
    while unsafe { acl_get_entry(acl, at, &mut entry) } == 0 {
        at = ACL_NEXT_ENTRY;
        let mut tag = 0;
        let mut permset = std::ptr::null_mut();
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0
            || (tag != ACL_EXTENDED_ALLOW && tag != ACL_EXTENDED_DENY)
            || unsafe { acl_get_permset(entry, &mut permset) } != 0
        {
            continue;
        }
        let has = |perm| unsafe { acl_get_perm_np(permset, perm) } == 1;
        let privilege = match (has(ACL_READ_DATA), has(ACL_WRITE_DATA)) {
            (false, false) => Privilege::Custom,
            (read, write) => Privilege::of(read, write),
        };
        let uuid = unsafe { acl_get_qualifier(entry) };
        if uuid.is_null() {
            continue;
        }
        let (mut id, mut kind) = (0, 0);
        let known = unsafe { mbr_uuid_to_id(uuid.cast(), &mut id, &mut kind) } == 0;
        unsafe { acl_free(uuid) };
        if !known {
            continue;
        }
        let group = kind == ID_TYPE_GID;
        grants.push(Grant {
            name: if group { group_name(id) } else { user_name(id) },
            group,
            me: !group && id == me,
            privilege,
            class: None,
            deny: tag == ACL_EXTENDED_DENY,
        });
    }
    unsafe { acl_free(acl) };
    grants
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_with_no_account_is_named_by_its_number() {
        assert_eq!(user_name(0), "system");
        assert_eq!(user_name(48_213), "uid 48213");
        assert_eq!(group_name(48_213), "gid 48213");
    }

    #[test]
    fn the_mode_bits_decide_who_may_list_a_folder() {
        let dir = std::env::temp_dir().join(format!("finder-fs-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(mode_lets_you_list(&dir));
        set_mode(&dir, 0o300).unwrap();
        let refused = mode_lets_you_list(&dir);
        set_mode(&dir, 0o700).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(!refused);
        assert!(!mode_lets_you_list(&dir));
    }

    #[test]
    fn a_folder_searches_what_it_can_read_or_write() {
        assert_eq!(with(0o755, true, Class::Group, Privilege::WriteOnly), 0o735);
        assert_eq!(
            with(0o755, true, Class::Everyone, Privilege::NoAccess),
            0o750
        );
        assert_eq!(with(0o700, true, Class::Group, Privilege::ReadOnly), 0o750);
        assert_eq!(
            with(0o4755, false, Class::Owner, Privilege::ReadOnly),
            0o4555
        );
        assert_eq!(
            with(0o644, false, Class::Everyone, Privilege::ReadWrite),
            0o646
        );
        assert_eq!(with(0o640, false, Class::Group, Privilege::Custom), 0o640);
    }

    #[test]
    fn rows_follow_the_mode_and_apply_reaches_every_enclosed_item() {
        let root =
            std::env::temp_dir().join(format!("finder-fs-permissions-{}", std::process::id()));
        let inner = root.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(inner.join("b.sh"), b"b").unwrap();
        set_mode(&inner.join("b.sh"), 0o755).unwrap();
        set_mode(&root, 0o755).unwrap();

        let rows = grants(&root).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].me);
        assert_eq!(rows[0].class, Some(Class::Owner));
        assert_eq!(rows[2].name, "everyone");
        assert_eq!(rows[1].privilege, Privilege::ReadOnly);
        assert_eq!(yours(&root), Privilege::ReadWrite);

        set(&root, Class::Group, Privilege::ReadWrite).unwrap();
        set(&root, Class::Everyone, Privilege::NoAccess).unwrap();
        assert_eq!(mode(&root).unwrap(), 0o770);
        assert_eq!(grants(&root).unwrap()[1].privilege, Privilege::ReadWrite);

        assert_eq!(apply_to_enclosed(&root).unwrap(), 3);
        assert_eq!(mode(&inner).unwrap(), 0o770);
        assert_eq!(mode(&root.join("a.txt")).unwrap(), 0o660);
        assert_eq!(mode(&inner.join("b.sh")).unwrap(), 0o771);
        assert_eq!(apply_to_enclosed(&root).unwrap(), 0);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
