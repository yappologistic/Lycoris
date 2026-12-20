//! Log rotation.

use std::fs;

use lycoris_store::{LOG_FILE_NAME, PREVIOUS_LOG_FILE_NAME, Paths, rotate_log};

#[test]
fn rotation_keeps_the_current_and_exactly_one_previous_log() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());

    for run in 1..=3 {
        let log = rotate_log(&paths).unwrap();
        assert_eq!(log, paths.log_dir().join(LOG_FILE_NAME));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "",
            "run {run} starts with an empty log"
        );
        fs::write(&log, format!("run {run}\n")).unwrap();
    }

    let mut names: Vec<String> = fs::read_dir(paths.log_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [LOG_FILE_NAME, PREVIOUS_LOG_FILE_NAME]);
    let dir = paths.log_dir();
    assert_eq!(
        fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap(),
        "run 3\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join(PREVIOUS_LOG_FILE_NAME)).unwrap(),
        "run 2\n"
    );
}

#[test]
fn first_rotation_creates_the_directory_and_no_previous_log() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());

    let log = rotate_log(&paths).unwrap();

    assert!(log.is_file());
    assert!(!paths.log_dir().join(PREVIOUS_LOG_FILE_NAME).exists());
}
