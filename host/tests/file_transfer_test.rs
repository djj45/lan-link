use tokio::io::AsyncReadExt;

use lan_control_host::file_transfer::{
    encode_rfc5987_filename, sanitize_file_name, FileTransferError, FileTransferStore,
};

#[test]
fn sanitizes_untrusted_filenames_against_path_traversal_and_dotfiles() {
    assert_eq!(sanitize_file_name("../../.ssh/id_rsa").unwrap(), "id_rsa");
    assert_eq!(
        sanitize_file_name(r"C:\Users\phone\白板照片.jpg").unwrap(),
        "白板照片.jpg"
    );
    assert_eq!(
        sanitize_file_name("...").err(),
        Some(FileTransferError::InvalidFileName)
    );
    assert_eq!(sanitize_file_name(".DS_Store").unwrap(), "DS_Store");
    assert_eq!(
        sanitize_file_name("   ").err(),
        Some(FileTransferError::InvalidFileName)
    );
}

#[tokio::test]
async fn streams_chunks_atomically_deduplicates_collisions_and_reads_back() {
    let temp_dir = std::env::temp_dir().join(format!(
        "lan_control_file_store_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    let store = FileTransferStore::new(&temp_dir);

    let chunks_1 = futures_util::stream::iter(vec![
        Ok::<_, &'static str>(b"hello ".as_slice()),
        Ok(b"camera photo 1".as_slice()),
    ]);
    let saved_1 = store
        .save_stream("Photo_20261218.jpg", chunks_1)
        .await
        .expect("first upload");
    assert_eq!(saved_1.name, "Photo_20261218.jpg");
    assert_eq!(saved_1.size_bytes, 20);

    // Second upload with identical filename must NOT overwrite first photo
    let chunks_2 =
        futures_util::stream::iter(vec![Ok::<_, &'static str>(b"second shot".as_slice())]);
    let saved_2 = store
        .save_stream("Photo_20261218.jpg", chunks_2)
        .await
        .expect("second upload");
    assert_eq!(saved_2.name, "Photo_20261218 (1).jpg");
    assert_eq!(saved_2.size_bytes, 11);

    let listed = store.list_files().await.expect("list files");
    assert_eq!(listed.len(), 2);

    // Path traversal on download must be rejected
    assert!(store.open_for_download("../etc/passwd").await.is_err());

    let (dl_name, dl_len, mut dl_file) = store
        .open_for_download("Photo_20261218.jpg")
        .await
        .expect("open first photo");
    assert_eq!(dl_name, "Photo_20261218.jpg");
    assert_eq!(dl_len, 20);
    let mut contents = String::new();
    dl_file.read_to_string(&mut contents).await.unwrap();
    assert_eq!(contents, "hello camera photo 1");

    assert_eq!(
        encode_rfc5987_filename("白板_1.jpg"),
        "%E7%99%BD%E6%9D%BF_1.jpg"
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn simultaneous_uploads_publish_distinct_intact_files_and_clean_up_failed_streams() {
    let dir = std::env::temp_dir().join(format!("lan-simultaneous-{}", std::process::id()));
    let store = FileTransferStore::new(&dir);
    let jobs = (0u8..8).map(|n| {
        let store = store.clone();
        async move {
            let stream = futures_util::stream::iter([Ok::<_, &str>(vec![n; 8192])]);
            let entry = store.save_stream("same.bin", stream).await.unwrap();
            (entry.name, n)
        }
    });
    let results = futures_util::future::join_all(jobs).await;
    for (name, n) in results {
        assert!(std::fs::read(dir.join(name)).unwrap() == vec![n; 8192]);
    }
    let failed = futures_util::stream::iter([Ok(vec![2]), Err("cancelled")]);
    assert!(store.save_stream("fail.bin", failed).await.is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 8);
    std::fs::remove_dir_all(dir).unwrap();
}
