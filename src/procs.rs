//! Stopping a job's whole process tree. A job runs in its own process group, but some tools leave
//! it: Gradle's daemon calls setsid, so signalling the group missed it, and once its parent died it
//! was reparented to launchd and lived on (a wedged one held Gradle's cache lock for hours). The
//! tree is collected while those processes are still descendants, then each one is signalled.

/// `root` and every process descended from it, from `ps`'s pid/ppid table.
pub fn tree(root: i32) -> Vec<i32> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .output();
    let table = out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    descendants(root, &table)
}

/// `root` plus its descendants in a `pid ppid` table.
fn descendants(root: i32, table: &str) -> Vec<i32> {
    let pairs: Vec<(i32, i32)> = table
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|n| n.parse::<i32>());
            Some((it.next()?.ok()?, it.next()?.ok()?))
        })
        .collect();
    let mut found = vec![root];
    let mut i = 0;
    while i < found.len() {
        let parent = found[i];
        found.extend(
            pairs
                .iter()
                .filter(|(pid, ppid)| *ppid == parent && !found.contains(pid))
                .map(|(pid, _)| *pid)
                .collect::<Vec<_>>(),
        );
        i += 1;
    }
    found
}

/// Sends `sig` to `root`'s process group and to every process in `pids` (a `tree` taken earlier).
pub fn signal(root: i32, pids: &[i32], sig: i32) {
    unsafe {
        libc::kill(-root, sig);
        for &p in pids {
            libc::kill(p, sig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendants_follow_the_whole_tree_and_nothing_else() {
        let table = "1 0\n10 1\n11 10\n12 11\n13 10\n20 1\n21 20\n";
        let mut d = descendants(10, table);
        d.sort();
        assert_eq!(d, [10, 11, 12, 13]);
    }

    #[test]
    fn a_process_that_left_the_group_is_still_stopped() {
        // A child that calls setsid, as Gradle's daemon does: signalling the group alone misses it.
        let mut parent = std::process::Command::new("sh")
            .args([
                "-c",
                "python3 -c 'import os,time; os.setsid(); time.sleep(60)' & wait",
            ])
            .spawn()
            .unwrap();
        let root = parent.id() as i32;
        let mut escaped = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            escaped = tree(root).into_iter().find(|&p| p != root);
            if escaped.is_some() {
                break;
            }
        }
        let escaped = escaped.expect("the child started");
        signal(root, &tree(root), libc::SIGKILL);
        let _ = parent.wait();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_ne!(
            unsafe { libc::kill(escaped, 0) },
            0,
            "the setsid child survived"
        );
    }
}
