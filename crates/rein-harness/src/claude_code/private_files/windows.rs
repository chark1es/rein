//! TEMP can be shared. Check against the process user's SID and protect the
//! directory with an inheritable, owner-only DACL before writing a token.
//!
//! Elevated accounts can share the default owner BUILTIN\Administrators.
//! Only TokenUser identifies the account that may claim a directory or file.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[derive(Default)]
struct Sid([u32; SECURITY_MAX_SID_SIZE as usize / 4]);

impl Sid {
    fn ptr(&mut self) -> PSID {
        self.0.as_mut_ptr().cast()
    }

    fn query(class: TOKEN_INFORMATION_CLASS) -> Option<Self> {
        if class != TokenUser && class != TokenOwner {
            return None;
        }
        let mut user = Self::default();
        // SAFETY: the aligned buffer fits TOKEN_USER or TOKEN_OWNER plus
        // a maximum-sized SID. Both start with the SID pointer. Copy the
        // SID before the buffer goes out of scope.
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut buf = [0u64; 16];
            let mut len = 0;
            let ok = GetTokenInformation(
                token,
                class,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut len,
            ) != 0;
            CloseHandle(token);
            (ok && CopySid(
                SECURITY_MAX_SID_SIZE,
                user.ptr(),
                *buf.as_ptr().cast::<PSID>(),
            ) != 0)
                .then_some(user)
        }
    }
}

/// Keep the verified handle for both ACL changes and deletion. The path
/// could name a different file by the time the operation completes.
fn open_owned(
    path: &Path,
    directory: bool,
    query: impl Fn(TOKEN_INFORMATION_CLASS) -> Option<Sid>,
) -> Option<(File, Sid)> {
    let mut user = query(TokenUser)?;
    let file = OpenOptions::new()
        .access_mode(
            FILE_READ_ATTRIBUTES | READ_CONTROL | if directory { WRITE_DAC } else { DELETE },
        )
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.is_dir() != directory {
        return None;
    }
    // SAFETY: request only the owner. The descriptor and SID stay in the
    // aligned buffer for the comparison. Any API failure rejects the path.
    unsafe {
        let mut buf = [0u64; 16];
        let descriptor = buf.as_mut_ptr().cast();
        let mut len = 0;
        let mut owner = null_mut();
        let mut defaulted = 0;
        if GetKernelObjectSecurity(
            file.as_raw_handle(),
            OWNER_SECURITY_INFORMATION,
            descriptor,
            size_of_val(&buf) as u32,
            &mut len,
        ) == 0
            || GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) == 0
            || owner.is_null()
            || EqualSid(user.ptr(), owner) == 0
        {
            return None;
        }
    }
    Some((file, user))
}

pub(super) fn remove_stale_owned(path: &Path, now: std::time::SystemTime) -> bool {
    let Some((file, _)) = open_owned(path, false, Sid::query) else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && super::stale(&meta, now))
    {
        return false;
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle stays open and the info class, pointer and size
    // describe the same live FILE_DISPOSITION_INFO.
    unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of_val(&disposition) as u32,
        ) != 0
    }
}

pub(super) fn restrict_directory(path: &Path) -> Option<()> {
    let (file, mut sid) = open_owned(path, true, Sid::query)?;
    // SAFETY: use the same verified handle. The aligned ACL buffer fits one
    // access-allowed ACE with a maximum-sized SID. Both it and the absolute
    // security descriptor live through SetKernelObjectSecurity.
    unsafe {
        let mut acl_buffer = [0u32; 32];
        let acl = acl_buffer.as_mut_ptr().cast();
        let mut sd = SECURITY_DESCRIPTOR::default();
        let descriptor = (&raw mut sd).cast();
        (InitializeAcl(acl, size_of_val(&acl_buffer) as u32, ACL_REVISION) != 0
            && AddAccessAllowedAceEx(
                acl,
                ACL_REVISION,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                FILE_ALL_ACCESS,
                sid.ptr(),
            ) != 0
            && InitializeSecurityDescriptor(descriptor, 1) != 0
            && SetSecurityDescriptorDacl(descriptor, 1, acl, 0) != 0
            && SetSecurityDescriptorControl(descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0
            && SetKernelObjectSecurity(
                file.as_raw_handle(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            ) != 0)
            .then_some(())
    }
}

/// CI can run elevated. Give positive fixtures an individual owner even
/// if the runner creates files owned by Administrators by default.
#[cfg(test)]
pub(super) fn set_test_owner(path: &Path) {
    if open_owned(path, path.is_dir(), Sid::query).is_some() {
        return;
    }
    let file = OpenOptions::new()
        .access_mode(WRITE_OWNER)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    let mut user = Sid::query(TokenUser).unwrap();
    // SAFETY: the descriptor and its owner SID stay live for the call.
    unsafe {
        let mut sd = SECURITY_DESCRIPTOR::default();
        let descriptor = (&raw mut sd).cast();
        assert_ne!(InitializeSecurityDescriptor(descriptor, 1), 0);
        assert_ne!(SetSecurityDescriptorOwner(descriptor, user.ptr(), 0), 0);
        assert_ne!(
            SetKernelObjectSecurity(file.as_raw_handle(), OWNER_SECURITY_INFORMATION, descriptor),
            0
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_directory_and_its_files_are_usable_by_the_owner() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join(super::super::dir_name());
        std::fs::create_dir(&dir).unwrap();
        set_test_owner(&dir);
        assert_eq!(super::super::private_dir_in(base.path()), Some(dir.clone()));
        let file = super::super::create_config_in(base.path()).unwrap();
        assert_eq!(file.path().parent(), Some(dir.as_path()));
        set_test_owner(file.path());
        assert!(open_owned(file.path(), false, Sid::query).is_some());
    }

    #[test]
    fn two_users_with_the_same_default_owner_cannot_claim_its_file() {
        let file = tempfile::NamedTempFile::new().unwrap();
        // This file has the process's actual default owner. Model two
        // distinct tokens with that owner and different individual SIDs.
        assert!(open_owned(file.path(), false, |_| Sid::query(TokenOwner)).is_some());
        for account in [WinLocalServiceSid, WinNetworkServiceSid] {
            let token = |class| {
                if class == TokenOwner {
                    return Sid::query(TokenOwner);
                }
                assert_eq!(class, TokenUser);
                let mut sid = Sid::default();
                let mut size = SECURITY_MAX_SID_SIZE;
                // SAFETY: both service SIDs fit and need no domain.
                unsafe {
                    assert_ne!(
                        CreateWellKnownSid(account, null_mut(), sid.ptr(), &mut size),
                        0
                    );
                }
                Some(sid)
            };
            assert!(open_owned(file.path(), false, token).is_none());
        }
        assert!(file.path().exists());
    }
}
