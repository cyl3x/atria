//! The GPU memory the process holds, from the usage stats the kernel reports for each open DRM
//! file in `/proc/self/fdinfo` (the kernel's `Documentation/gpu/drm-usage-stats.rst`). Read on
//! request; it doesn't know which window holds what.

use std::{collections::BTreeSet, fs, path::Path};

/// Bytes the process's GPU clients hold, over every memory region of every DRM client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemory {
    /// Every buffer the clients hold, shared ones included (`drm-total-*`, or `drm-memory-*`
    /// of drivers older than those keys).
    pub total: u64,
    /// The part of it that is resident (`drm-resident-*`); 0 where the driver doesn't say.
    pub resident: u64,
    /// The part the kernel may take back under pressure (`drm-purgeable-*`): mostly Mesa's cache
    /// of freed buffers, which it empties a second or so after the next allocation; 0 where the
    /// driver doesn't say.
    pub purgeable: u64,
}

/// What the process's open DRM files hold now. Reads `/proc/self/fd` and those files' `fdinfo`:
/// on request, not per frame; any thread.
///
/// `None` when no open DRM file reports memory: under the software renderer and llvmpipe, which
/// open none, or with a driver that has no usage stats.
pub fn gpu_memory() -> Option<GpuMemory> {
    read(Path::new("/proc/self"))
}

/// [`gpu_memory`] of the process whose `/proc` directory is `process`.
fn read(process: &Path) -> Option<GpuMemory> {
    let mut clients = BTreeSet::new();
    let mut sum: Option<GpuMemory> = None;
    for entry in fs::read_dir(process.join("fd")).ok()?.flatten() {
        let is_drm = fs::read_link(entry.path()).is_ok_and(|target| target.starts_with("/dev/dri"));
        if !is_drm {
            continue;
        }
        let Ok(info) = fs::read_to_string(process.join("fdinfo").join(entry.file_name())) else {
            continue;
        };
        let Some(client) = parse(&info) else {
            continue;
        };
        // a duplicated descriptor reports its client again
        if !clients.insert(client.id) {
            continue;
        }
        let sum = sum.get_or_insert_default();
        sum.total = sum.total.saturating_add(client.memory.total);
        sum.resident = sum.resident.saturating_add(client.memory.resident);
        sum.purgeable = sum.purgeable.saturating_add(client.memory.purgeable);
    }
    sum
}

#[derive(Debug, PartialEq, Eq)]
struct Client {
    id: u64,
    memory: GpuMemory,
}

/// One DRM file's `fdinfo`; `None` without a client id or without memory keys.
fn parse(info: &str) -> Option<Client> {
    let mut id = None;
    let (mut total, mut older) = (None::<u64>, None::<u64>);
    let (mut resident, mut purgeable) = (0_u64, 0_u64);
    let add = |sum: Option<u64>, value: &str| Some(sum.unwrap_or(0).saturating_add(bytes(value)));
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key == "drm-client-id" {
            id = value.trim().parse().ok();
        } else if key.starts_with("drm-total-") {
            total = add(total, value);
        } else if key.starts_with("drm-resident-") {
            resident = resident.saturating_add(bytes(value));
        } else if key.starts_with("drm-purgeable-") {
            purgeable = purgeable.saturating_add(bytes(value));
        } else if key.starts_with("drm-memory-") {
            older = add(older, value);
        }
    }
    Some(Client {
        id: id?,
        memory: GpuMemory {
            total: total.or(older)?,
            resident,
            purgeable,
        },
    })
}

/// A value of the usage stats: an integer and an optional unit; 0 when it doesn't parse.
fn bytes(value: &str) -> u64 {
    let mut parts = value.split_whitespace();
    let Some(Ok(number)) = parts.next().map(str::parse::<u64>) else {
        return 0;
    };
    let unit: u64 = match parts.next() {
        None => 1,
        Some("KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return 0,
    };
    number.saturating_mul(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// i915 on a laptop, as the kernel wrote it.
    const I915: &str = "pos:\t0\nflags:\t02100002\nmnt_id:\t26\nino:\t1046\ndrm-driver:\ti915\n\
        drm-client-id:\t170\ndrm-pdev:\t0000:00:02.0\ndrm-total-system0:\t476688 KiB\n\
        drm-shared-system0:\t25088 KiB\ndrm-active-system0:\t0\ndrm-resident-system0:\t252048 KiB\n\
        drm-purgeable-system0:\t8884 KiB\ndrm-total-stolen-local0:\t0\ndrm-shared-stolen-local0:\t0\n\
        drm-resident-stolen-local0:\t0\ndrm-engine-render:\t30662433360 ns\n";

    #[test]
    fn every_region_of_a_client_counts() {
        assert_eq!(
            parse(I915),
            Some(Client {
                id: 170,
                memory: GpuMemory {
                    total: 476_688 * 1024,
                    resident: 252_048 * 1024,
                    purgeable: 8884 * 1024,
                },
            })
        );
    }

    #[test]
    fn an_older_driver_reports_its_memory_keys_as_the_total() {
        let amdgpu = "drm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-memory-vram:\t2 MiB\n\
            drm-memory-gtt:\t512 KiB\ndrm-memory-cpu:\t0 KiB\n";
        let client = parse(amdgpu).expect("a client");
        assert_eq!(client.memory.total, (2 << 20) + (512 << 10));
        assert_eq!(client.memory.resident, 0);
    }

    #[test]
    fn a_file_without_a_client_or_memory_reports_nothing() {
        assert_eq!(
            parse("drm-driver:\ti915\ndrm-total-system0:\t1 KiB\n"),
            None
        );
        assert_eq!(
            parse("drm-driver:\ti915\ndrm-client-id:\t3\ndrm-engine-render:\t5 ns\n"),
            None
        );
    }

    #[test]
    fn units_scale_and_unknown_ones_count_nothing() {
        assert_eq!(bytes(" 3"), 3);
        assert_eq!(bytes("\t2 KiB"), 2048);
        assert_eq!(bytes("1 GiB"), 1 << 30);
        assert_eq!(bytes("1 TiB"), 0);
        assert_eq!(bytes("lots"), 0);
    }

    #[test]
    fn a_client_open_twice_counts_once_and_other_files_not_at_all() {
        let process = tempfile::tempdir().expect("a directory");
        let (fd, fdinfo) = (process.path().join("fd"), process.path().join("fdinfo"));
        fs::create_dir(&fd).expect("fd");
        fs::create_dir(&fdinfo).expect("fdinfo");
        let open = |number: &str, target: &str, info: &str| {
            std::os::unix::fs::symlink(target, fd.join(number)).expect("a link");
            fs::write(fdinfo.join(number), info).expect("its fdinfo");
        };
        open("5", "/dev/dri/renderD128", I915);
        open("6", "/dev/dri/renderD128", I915);
        open("7", "/dev/dri/card1", &I915.replace("\t170\n", "\t171\n"));
        open("8", "/tmp/not-a-gpu", I915);
        let memory = read(process.path()).expect("memory");
        assert_eq!(memory.total, 2 * 476_688 * 1024);
        assert_eq!(memory.resident, 2 * 252_048 * 1024);
        assert_eq!(memory.purgeable, 2 * 8884 * 1024);
    }

    #[test]
    fn a_process_without_drm_files_has_none() {
        let process = tempfile::tempdir().expect("a directory");
        fs::create_dir(process.path().join("fd")).expect("fd");
        assert_eq!(read(process.path()), None);
    }
}
