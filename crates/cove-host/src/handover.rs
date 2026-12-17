//! Open files a restarting host hands to the program it `exec`s: the pipes of the Claude Code processes that keep
//! running across the restart.
//!
//! Before `exec` they travel as `SCM_RIGHTS` over a socket pair whose receiving end becomes fd 0: fd 0 survives
//! `exec`, and std treats it as always open, so the started program reads it without `unsafe`. [`take`] reads the
//! files back as owned fds and puts `/dev/null` back on fd 0. No file is left open by number: one that were would
//! keep a CLI's stdin open after the host closes its own end.
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

/// Files per message, under the kernels' limits on one `SCM_RIGHTS` message.
const PER_MESSAGE: usize = 200;

/// Queue `fds` on fd 0, in order, for the program this process `exec`s next.
pub fn give(fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    let (tx, rx) = UnixStream::pair()?;
    for chunk in fds.chunks(PER_MESSAGE) {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(PER_MESSAGE))];
        let mut anc = SendAncillaryBuffer::new(&mut space);
        if !anc.push(SendAncillaryMessage::ScmRights(chunk)) {
            return Err(io::Error::other(
                "the file descriptors do not fit one message",
            ));
        }
        rustix::net::sendmsg(&tx, &[io::IoSlice::new(&[1])], &mut anc, SendFlags::empty())?;
    }
    // The queued messages stay readable after the sending end closes.
    drop(tx);
    rustix::stdio::dup2_stdin(&rx)?;
    Ok(())
}

/// The files the program before this `exec` gave, in order. Call it only when that program recorded a hand-over:
/// fd 0 is then the socket [`give`] left. Puts `/dev/null` back on fd 0.
pub fn take() -> io::Result<Vec<OwnedFd>> {
    let mut fds = Vec::new();
    let result = loop {
        let mut byte = [0u8; 1];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(PER_MESSAGE))];
        let mut anc = RecvAncillaryBuffer::new(&mut space);
        match rustix::net::recvmsg(
            rustix::stdio::stdin(),
            &mut [io::IoSliceMut::new(&mut byte)],
            &mut anc,
            RecvFlags::DONTWAIT,
        ) {
            Ok(msg) if msg.bytes == 0 => break Ok(()),
            Ok(msg) => {
                for m in anc.drain() {
                    if let RecvAncillaryMessage::ScmRights(received) = m {
                        fds.extend(received);
                    }
                }
                if msg.flags.contains(ReturnFlags::CTRUNC) {
                    break Err(io::Error::other("some handed-over files were cut off"));
                }
            }
            Err(rustix::io::Errno::AGAIN) => break Ok(()),
            Err(e) => break Err(e.into()),
        }
    };
    rustix::stdio::dup2_stdin(std::fs::File::open("/dev/null")?)?;
    result.map(|()| fds)
}
