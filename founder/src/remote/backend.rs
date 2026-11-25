//! The two kinds of server the remote layer speaks to, behind one set of calls.

use std::path::Path;

use finder_gdrive::Drive;
use finder_sftp::{Address, Attrs, Entry, Error, Lane, Server};

#[derive(Clone)]
pub(crate) enum Remote {
    Sftp(Server),
    Drive(Drive),
}

macro_rules! each {
    ($self:ident, $server:ident => $call:expr) => {
        match $self {
            Remote::Sftp($server) => $call,
            Remote::Drive($server) => $call,
        }
    };
}

impl Remote {
    pub(crate) fn on(&self, lane: Lane) -> Remote {
        match self {
            Remote::Sftp(server) => Remote::Sftp(server.on(lane)),
            Remote::Drive(drive) => Remote::Drive(drive.on(lane)),
        }
    }

    pub(crate) fn drive(&self) -> Option<&Drive> {
        match self {
            Remote::Drive(drive) => Some(drive),
            Remote::Sftp(_) => None,
        }
    }

    pub(crate) fn address(&self) -> &Address {
        each!(self, server => server.address())
    }

    pub(crate) fn home(&self) -> &str {
        each!(self, server => server.home())
    }

    pub(crate) fn list(&self, dir: &str) -> Result<Vec<Entry>, Error> {
        each!(self, server => server.list(dir))
    }

    pub(crate) fn stat(&self, path: &str) -> Result<Attrs, Error> {
        each!(self, server => server.stat(path))
    }

    pub(crate) fn stat_follow(&self, path: &str) -> Result<Attrs, Error> {
        each!(self, server => server.stat_follow(path))
    }

    pub(crate) fn readlink(&self, path: &str) -> Result<String, Error> {
        each!(self, server => server.readlink(path))
    }

    pub(crate) fn symlink(&self, target: &str, link: &str) -> Result<(), Error> {
        each!(self, server => server.symlink(target, link))
    }

    pub(crate) fn mkdir(&self, path: &str) -> Result<(), Error> {
        each!(self, server => server.mkdir(path))
    }

    pub(crate) fn rmdir(&self, path: &str) -> Result<(), Error> {
        each!(self, server => server.rmdir(path))
    }

    pub(crate) fn remove(&self, path: &str) -> Result<(), Error> {
        each!(self, server => server.remove(path))
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        each!(self, server => server.rename(from, to))
    }

    pub(crate) fn set_permissions(&self, path: &str, mode: u32) -> Result<(), Error> {
        each!(self, server => server.set_permissions(path, mode))
    }

    pub(crate) fn copy_data(&self, from: &str, to: &str) -> Option<Result<(), Error>> {
        each!(self, server => server.copy_data(from, to))
    }

    pub(crate) fn disconnect(&self) {
        each!(self, server => server.disconnect())
    }

    pub(crate) fn download(
        &self,
        remote: &str,
        local: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), Error> {
        each!(self, server => server.download(remote, local, progress))
    }

    pub(crate) fn upload(
        &self,
        local: &Path,
        remote: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), Error> {
        each!(self, server => server.upload(local, remote, progress))
    }

    pub(crate) fn read_range(&self, remote: &str, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        each!(self, server => server.read_range(remote, offset, len))
    }
}
