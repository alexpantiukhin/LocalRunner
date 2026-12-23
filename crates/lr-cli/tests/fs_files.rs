mod common;

use common::TempDir;
use lr_abstractions::Files;
use lr_cli::fs_files::StdFiles;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_of_one_path_leave_one_whole_file() {
    let dir = TempDir::new("files");
    let path = Arc::new(dir.path().join("sub").join("handle.json"));
    let mut tasks = Vec::new();
    for i in 0..32u8 {
        let path = path.clone();
        tasks.push(tokio::spawn(async move {
            StdFiles
                .write(&path, &vec![b'a' + (i % 26); 64 * 1024])
                .await
        }));
    }
    for t in tasks {
        t.await.unwrap().expect("write succeeds");
    }
    let data = StdFiles.read(&path).await.unwrap().expect("file exists");
    assert_eq!(data.len(), 64 * 1024);
    assert!(data.iter().all(|b| *b == data[0]), "mixed content");
    let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 1, "temporary files left: {left:?}");
}

#[tokio::test]
async fn directories_are_listed_without_files_and_links() {
    let dir = TempDir::new("dirs");
    let root = dir.path().join("cache");
    assert!(StdFiles.list_dirs(&root).await.unwrap().is_empty());
    std::fs::create_dir_all(root.join("b")).unwrap();
    std::fs::create_dir_all(root.join("a/deeper")).unwrap();
    std::fs::write(root.join("file"), b"x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), root.join("link")).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(root.join("link"))
        .arg(dir.path())
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(StdFiles.list_dirs(&root).await.unwrap(), ["a", "b"]);
    assert_eq!(StdFiles.list_files(&root).await.unwrap(), ["file"]);
    #[cfg(any(unix, windows))]
    assert!(StdFiles.is_link(&root.join("link")).await.unwrap());
    for plain in ["a", "file", "missing"] {
        assert!(
            !StdFiles.is_link(&root.join(plain)).await.unwrap(),
            "{plain}"
        );
    }
}
