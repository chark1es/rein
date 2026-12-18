//! TEMP can be shared. Check against the process user's SID and protect the
//! directory with an inheritable, owner-only DACL before writing a token.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_ALL};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[derive(Default)]
struct Sid([u32; SECURITY_MAX_SID_SIZE as usize / 4]);

impl Sid {
    fn ptr(&mut self) -> PSID {
        self.0.as_mut_ptr().cast()
    }

    fn current() -> Option<Self> {
        let mut sid = Self::default();
        // SAFETY: the aligned buffer holds TOKEN_USER and a maximum-sized
        // SID. Copy the SID while the buffer is live and close the token once.
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut buf = [0u64; 16];
            let mut len = 0;
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut len,
            );
            CloseHandle(token);
            if ok == 0 {
                return None;
            }
            let user = &*buf.as_ptr().cast::<TOKEN_USER>();
            (CopySid(SECURITY_MAX_SID_SIZE, sid.ptr(), user.User.Sid) != 0).then_some(sid)
        }
    }

    fn open_owned(&mut self, path: &Path, directory: bool) -> Option<File> {
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        const READ_CONTROL: u32 = 0x20000;
        const WRITE_DAC: u32 = 0x40000;
        const OPEN_REPARSE_POINT: u32 = 0x00200000;
        const BACKUP_SEMANTICS: u32 = 0x02000000;
        const REPARSE_POINT: u32 = 0x400;
        let file = OpenOptions::new()
            .access_mode(
                FILE_READ_ATTRIBUTES | READ_CONTROL | if directory { WRITE_DAC } else { 0 },
            )
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if meta.file_attributes() & REPARSE_POINT != 0 || meta.is_dir() != directory {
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
                || EqualSid(self.ptr(), owner) == 0
            {
                return None;
            }
        }
        Some(file)
    }
}

pub(super) fn owned_file(path: &Path) -> bool {
    Sid::current()
        .and_then(|mut sid| sid.open_owned(path, false))
        .is_some()
}

pub(super) fn restrict_directory(path: &Path) -> Option<()> {
    let mut sid = Sid::current()?;
    let file = sid.open_owned(path, true)?;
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
                GENERIC_ALL,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_foreign_file_cannot_pass_the_owner_check() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(owned_file(file.path()));
        // Check the same file as a different SID without needing a second login.
        let mut other = Sid::default();
        let mut size = SECURITY_MAX_SID_SIZE;
        // SAFETY: the output holds a maximum-sized SID. WinNullSid needs no domain.
        unsafe {
            assert_ne!(
                CreateWellKnownSid(WinNullSid, null_mut(), other.ptr(), &mut size),
                0
            );
        }
        assert!(other.open_owned(file.path(), false).is_none());
    }

    #[test]
    fn a_private_directory_and_its_files_are_usable_by_the_owner() {
        let base = tempfile::tempdir().unwrap();
        let dir = super::super::private_dir_in(base.path()).unwrap();
        assert_eq!(super::super::private_dir_in(base.path()), Some(dir.clone()));
        let file = tempfile::NamedTempFile::new_in(dir).unwrap();
        assert!(owned_file(file.path()));
    }
}
