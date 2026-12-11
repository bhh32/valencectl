use super::{Setting, Unread, files_in, settings};
use std::{env, fs, io, path::PathBuf, process};

fn set(path: &str, value: &str, quiet: bool) -> Result<Setting, Unread> {
    Ok(Setting {
        path: PathBuf::from(path),
        value: value.to_owned(),
        quiet,
    })
}

#[test]
fn lines_read_as_settings() {
    let text = "\
# a comment
; another

vm.max_map_count = 2147483642
  kernel/random/uuid=1
- net.ipv4.ip_forward = 0
vm.drop_caches
";
    assert_eq!(
        settings(text),
        [
            set("/proc/sys/vm/max_map_count", "2147483642", false),
            set("/proc/sys/kernel/random/uuid", "1", false),
            set("/proc/sys/net/ipv4/ip_forward", "0", true),
            Err(Unread("vm.drop_caches".to_owned())),
        ]
    );
}

#[test]
fn no_key_leaves_proc_sys() {
    assert_eq!(
        settings("/etc/shadow = x\n../../etc/shadow = x\n.. = x\n"),
        [
            set("/proc/sys/etc/shadow", "x", false),
            set("/proc/sys/etc/shadow", "x", false),
            Err(Unread(".. = x".to_owned())),
        ]
    );
}

#[test]
fn an_earlier_directory_hides_a_later_file() -> io::Result<()> {
    let root = env::temp_dir().join(format!("valencectl-sys-{}", process::id()));
    let (first, second, absent) = (root.join("etc"), root.join("lib"), root.join("run"));
    fs::create_dir_all(&first)?;
    fs::create_dir_all(&second)?;
    fs::write(first.join("30-vm.conf"), "")?;
    fs::write(second.join("30-vm.conf"), "")?;
    fs::write(second.join("10-net.conf"), "")?;
    fs::write(second.join("notes.txt"), "")?;
    let found = files_in(&[first.as_path(), absent.as_path(), second.as_path()]);
    fs::remove_dir_all(&root)?;
    assert_eq!(
        found?,
        [second.join("10-net.conf"), first.join("30-vm.conf")]
    );
    Ok(())
}
