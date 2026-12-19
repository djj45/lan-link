//! Windows file handles and per-user state security.
use std::{fs, io, os::windows::io::AsRawHandle};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT,
};

use std::{
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{LocalFree, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Security::{
        Authorization::{GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, WRITE_DAC,
    },
    System::{
        SystemServices::SECURITY_DESCRIPTOR_REVISION,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub(crate) fn regular_file_info(file: &impl AsRawHandle) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(info)
}

// Both TOKEN_USER and the ACL need aligned storage. The token buffer includes
// room for SECURITY_MAX_SID_SIZE and the ACL holds one ACCESS_ALLOWED_ACE.
struct UserAcl([u32; 32]);

impl UserAcl {
    fn new() -> io::Result<Self> {
        let mut acl = Self([0; 32]);
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut data = [0usize; 32];
            let mut len = 0;
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                data.as_mut_ptr().cast(),
                size_of_val(&data) as u32,
                &mut len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let sid = (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let ptr = acl.0.as_mut_ptr().cast();
            if InitializeAcl(ptr, size_of_val(&acl.0) as u32, ACL_REVISION) == 0
                || AddAccessAllowedAce(ptr, ACL_REVISION, FILE_ALL_ACCESS, sid) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(acl)
    }

    fn ptr(&self) -> *const ACL {
        self.0.as_ptr().cast()
    }
}

/// Set the protected DACL at creation. No uploaded bytes or private keys are
/// written while the file inherits broader access from a Downloads directory.
pub(super) fn create_private(path: &Path) -> io::Result<fs::File> {
    let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    let acl = UserAcl::new()?;
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
    unsafe {
        if InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) == 0
            || SetSecurityDescriptorDacl(sd, 1, acl.ptr(), 0) == 0
            || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_DELETE,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(fs::File::from_raw_handle(handle))
    }
}

/// Use the same handle for link checks, ACL updates and parsing, including
/// existing state saved before the Windows backend was introduced.
pub(super) fn open_private(path: &Path) -> io::Result<fs::File> {
    let file = fs::File::options()
        .access_mode(GENERIC_READ | WRITE_DAC)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if regular_file_info(&file)?.nNumberOfLinks != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private state must have one link",
        ));
    }
    let acl = UserAcl::new()?;
    let err = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl.ptr(),
            null(),
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    Ok(file)
}

/// Check an empty file after closing and reopening it. Some filesystems
/// accept security descriptors at creation but discard them on disk.
pub(crate) fn verify_private_storage(dir: &Path) -> io::Result<()> {
    let (probe, handle) = super::StagedFile::create(dir)?;
    drop(handle);
    let file = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&probe.0)?;
    regular_file_info(&file)?;
    let expected = UserAcl::new()?;
    unsafe {
        let mut sd = null_mut();
        let mut acl = null_mut();
        let err = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let (mut control, mut revision) = (0, 0);
        let protected = GetSecurityDescriptorControl(sd, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0;
        let ok =
            protected && !acl.is_null() && (*acl).AceCount == 1 && same_entry(acl, expected.ptr());
        LocalFree(sd);
        if !ok {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The file system did not preserve the current user's access rules",
            ));
        }
    }
    Ok(())
}

// Compare just the ACE. Windows may compact the reserved capacity of the ACL.
unsafe fn same_entry(actual: *const ACL, expected: *const ACL) -> bool {
    let (mut a, mut b) = (null_mut(), null_mut());
    if GetAce(actual, 0, &mut a) == 0 || GetAce(expected, 0, &mut b) == 0 {
        return false;
    }
    let len = (*b.cast::<ACE_HEADER>()).AceSize;
    (*a.cast::<ACE_HEADER>()).AceSize == len
        && std::slice::from_raw_parts(a.cast::<u8>(), usize::from(len))
            == std::slice::from_raw_parts(b.cast::<u8>(), usize::from(len))
}
