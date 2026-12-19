#![cfg(windows)]
use std::{fs, os::windows::io::AsRawHandle, path::Path, ptr::null_mut};

use lan_control_host::{
    pairing::PairingStore,
    transport::{LaunchOptions, Transport},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::FILE_ALL_ACCESS,
    System::{
        SystemServices::ACCESS_ALLOWED_ACE_TYPE,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

fn assert_private(path: &Path) {
    let file = fs::File::open(path).unwrap();
    unsafe {
        let mut descriptor = null_mut();
        let mut acl = null_mut();
        assert_eq!(
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor
            ),
            0
        );
        assert!(!acl.is_null());
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            GetSecurityDescriptorControl(descriptor, &mut control, &mut revision),
            0
        );
        assert_ne!(
            control & SE_DACL_PROTECTED,
            0,
            "must not inherit other access"
        );
        assert_eq!((*acl).AceCount, 1, "only one user may read state");
        let mut ace = null_mut();
        assert_ne!(GetAce(acl, 0, &mut ace), 0);
        let allow = &*ace.cast::<ACCESS_ALLOWED_ACE>();
        assert_eq!(u32::from(allow.Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
        assert_eq!(allow.Mask, FILE_ALL_ACCESS);
        let mut token = null_mut();
        let mut data = [0usize; 32];
        let mut len = 0;
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        assert_ne!(
            GetTokenInformation(
                token,
                TokenUser,
                data.as_mut_ptr().cast(),
                size_of_val(&data) as u32,
                &mut len
            ),
            0
        );
        let sid = (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        assert_ne!(
            EqualSid(sid, std::ptr::addr_of!(allow.SidStart).cast_mut().cast()),
            0
        );
        CloseHandle(token);
        LocalFree(descriptor);
    }
}

#[test]
fn state_is_private_on_first_write_update_and_reopening_legacy_files() {
    let root = std::env::temp_dir().join(format!("lan-private-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("配对.json");
    let mut db = PairingStore::load_with_persistence(&path).unwrap();
    assert_private(&path);
    let t = db.issue_random_ticket(10, 60);
    db.redeem_ticket(&t.code, "phone", "Phone", 11).unwrap();
    assert_private(&path);
    let legacy = root.join("old.json");
    fs::write(&legacy, fs::read(&path).unwrap()).unwrap();
    let old = PairingStore::load_with_persistence(&legacy).unwrap();
    assert_eq!(old.host_public_key(), db.host_public_key());
    assert_private(&legacy);
    let transport = root.join("https.json");
    Transport::load(
        &transport,
        LaunchOptions::parse(["--https".to_string()]).unwrap(),
    )
    .unwrap();
    assert_private(&transport);
    fs::remove_dir_all(root).unwrap();
}
