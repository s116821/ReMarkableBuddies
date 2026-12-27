//! Inspect the retained portrait RM1 GPIO reader with an independent event queue.
use super::{
    descriptor_identity, inventory, DescriptorIdentity, DeviceModel, Identity, InputObserver,
};
use anyhow::{ensure, Context, Result};
use nix::{
    libc,
    poll::{poll, PollFd, PollFlags, PollTimeout},
};
use std::{
    fs::OpenOptions,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
};

const NODE: &str = "/dev/input/event1";
const SYSFS: &str = "/sys/devices/soc0/gpio-keys/input/input1";
const KEY_BYTES: usize = libc::KEY_CNT / 8;
type KeyMap = [u8; KEY_BYTES];

// EVIOCGBIT(EV_KEY, len) and EVIOCGKEY(len). Preserve the kernel byte counts
// so that a short reply cannot pass as a zero-padded capability or idle map.
nix::ioctl_read_buf!(key_capabilities, b'E', 0x21, u8);
nix::ioctl_read_buf!(key_state, b'E', 0x18, u8);

fn button_node(path: &Path, identity: &Identity, name: Option<&str>) -> Result<bool> {
    let expected = path == Path::new(NODE);
    ensure!(
        (identity.device == libc::makedev(13, 65)) == expected
            && (identity.sysfs == Path::new(SYSFS)) == expected
            && (name == Some("gpio-keys")) == expected,
        "Unexpected or ambiguous RM1 GPIO source"
    );
    Ok(expected)
}

fn check_reader(identity: &Identity, opened: DescriptorIdentity, flags: libc::c_int) -> Result<()> {
    ensure!(
        opened.inode == identity.inode && opened.device == identity.device,
        "RM1 input descriptor changed"
    );
    ensure!(
        flags >= 0 && flags & (libc::O_ACCMODE | libc::O_PATH) == libc::O_RDONLY,
        "Expected a read-only RM1 input descriptor"
    );
    Ok(())
}

fn check_maps(
    capabilities: &KeyMap,
    capability_len: libc::c_int,
    state: &KeyMap,
    state_len: libc::c_int,
) -> Result<()> {
    ensure!(
        capability_len == KEY_BYTES as libc::c_int && state_len == KEY_BYTES as libc::c_int,
        "Incomplete RM1 key snapshot"
    );
    let mut expected = [0u8; KEY_BYTES];
    for code in [102usize, 105, 106, 116, 143] {
        expected[code / 8] |= 1 << (code % 8);
    }
    ensure!(capabilities == &expected, "Unexpected RM1 GPIO key set");
    ensure!(state == &[0; KEY_BYTES], "RM1 GPIO key held");
    Ok(())
}

fn check_fd(identity: &Identity, fd: BorrowedFd<'_>) -> Result<()> {
    // SAFETY: F_GETFL only queries flags on this borrowed, live fd.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    check_reader(identity, descriptor_identity(fd)?, flags)
}

fn require_idle(result: nix::Result<libc::c_int>) -> Result<()> {
    // A ready descriptor includes POLLERR/HUP/NVAL. Even EINTR is a refusal.
    ensure!(result? == 0, "Pending input during RM1 button inspection");
    Ok(())
}

impl InputObserver {
    pub(in crate::device) fn rm1_button_inspector() -> Result<impl Fn() -> Result<()>> {
        crate::device::require_rm1_profile()?;
        // EVIOCGKEY can flush this client's queued EV_KEY events, including
        // during observer seeding. Open a separate client first. A dup would
        // share the queue. Never issue a state query or read on this client.
        let witness = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(NODE)?;
        let observer = Self::new(super::TriggerCorner::LowerRight, None)?;
        Ok(move || {
            crate::device::require_rm1_profile()?;
            observer.verify_rm1_buttons(witness.as_fd())
        })
    }

    fn verify_rm1_buttons(&self, witness: BorrowedFd<'_>) -> Result<()> {
        ensure!(
            self.model == DeviceModel::Remarkable1 && self.quiescent(),
            "Expected a quiet RM1 input observer"
        );
        ensure!(
            !self.sources.is_empty() && self.sources.len() == self.inventory.len(),
            "Incomplete RM1 input inventory"
        );
        let mut fds = self
            .sources
            .iter()
            .map(|source| PollFd::new(source.device.as_fd(), PollFlags::POLLIN))
            .collect::<Vec<_>>();
        fds.push(PollFd::new(witness, PollFlags::POLLIN));
        let mut quiet = || require_idle(poll(&mut fds, PollTimeout::ZERO));
        quiet()?;
        ensure!(inventory()? == self.inventory, "RM1 inputs changed");

        // RM1 open retains every source in inventory order, with no exclusions.
        let mut buttons = None;
        for ((path, identity), source) in self.inventory.iter().zip(&self.sources) {
            ensure!(identity == &source.identity, "RM1 input source changed");
            let fd = source.device.as_fd();
            check_fd(identity, fd)?;
            if button_node(path, identity, source.device.name())? {
                ensure!(!source.touch && buttons.is_none(), "Ambiguous RM1 buttons");
                check_fd(identity, witness)?;
                buttons = Some(fd);
            }
        }
        let fd = buttons.context("Missing RM1 GPIO reader")?.as_raw_fd();
        let mut capabilities = [0; KEY_BYTES];
        let mut state = [0; KEY_BYTES];
        // SAFETY: both read ioctls use the retained live fd and encode the
        // exact length of the supplied writable byte slice in the request.
        let capability_len = unsafe { key_capabilities(fd, &mut capabilities) }?;
        quiet()?;
        let state_len = unsafe { key_state(fd, &mut state) }?;
        check_maps(&capabilities, capability_len, &state, state_len)?;
        ensure!(inventory()? == self.inventory, "RM1 inputs changed");
        quiet()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::errno::Errno;

    #[test]
    fn stale_writable_or_path_only_descriptors_are_refused() {
        let identity = Identity {
            inode: 42,
            device: libc::makedev(13, 65),
            sysfs: SYSFS.into(),
        };
        let mut opened = DescriptorIdentity {
            inode: identity.inode,
            device: identity.device,
        };
        check_reader(&identity, opened, libc::O_RDONLY | libc::O_NONBLOCK).unwrap();
        for flags in [-1, libc::O_WRONLY, libc::O_RDWR, libc::O_PATH] {
            assert!(check_reader(&identity, opened, flags).is_err());
        }
        opened.inode += 1;
        assert!(check_reader(&identity, opened, libc::O_RDONLY).is_err());
        opened.inode = identity.inode;
        opened.device = libc::makedev(13, 66);
        assert!(check_reader(&identity, opened, libc::O_RDONLY).is_err());
    }

    #[test]
    fn only_event1_can_match_any_gpio_identifier() {
        let gpio = Identity {
            inode: 42,
            device: libc::makedev(13, 65),
            sysfs: SYSFS.into(),
        };
        let name = Some("gpio-keys");
        let node = Path::new(NODE);
        let other = Path::new("/dev/input/event3");
        assert!(button_node(node, &gpio, name).unwrap());
        assert!(button_node(node, &gpio, None).is_err());
        assert!(button_node(other, &gpio, name).is_err());
        let mut alias = gpio.clone();
        alias.device = libc::makedev(13, 67);
        assert!(button_node(node, &alias, name).is_err());
        assert!(button_node(other, &alias, None).is_err());
        alias.sysfs = "/sys/devices/other".into();
        assert!(button_node(other, &alias, name).is_err());
        assert!(!button_node(other, &alias, None).unwrap());
        alias.device = gpio.device;
        assert!(button_node(node, &alias, name).is_err());
        assert!(button_node(other, &alias, None).is_err());
    }

    #[test]
    fn both_maps_must_be_complete_exact_and_idle() {
        let mut caps = [0; KEY_BYTES];
        caps[12..18].copy_from_slice(&[0x40, 0x06, 0x10, 0, 0, 0x80]);
        let idle = [0; KEY_BYTES];
        let len = KEY_BYTES as libc::c_int;
        check_maps(&caps, len, &idle, len).unwrap();
        for wrong in [0, len - 1, len + 1] {
            assert!(check_maps(&caps, wrong, &idle, len).is_err());
            assert!(check_maps(&caps, len, &idle, wrong).is_err());
        }
        for key in [0, 102, 105, 106, 116, 143, libc::KEY_CNT - 1] {
            let mut changed = caps;
            changed[key / 8] ^= 1 << (key % 8);
            assert!(check_maps(&changed, len, &idle, len).is_err());
            let mut held = idle;
            held[key / 8] |= 1 << (key % 8);
            assert!(check_maps(&caps, len, &held, len).is_err());
        }
    }

    #[test]
    fn pending_input_or_inconclusive_poll_cannot_pass() {
        require_idle(Ok(0)).unwrap();
        assert!(require_idle(Ok(1)).is_err());
        assert!(require_idle(Err(Errno::EINTR)).is_err());
        assert!(require_idle(Err(Errno::EIO)).is_err());
    }
}
