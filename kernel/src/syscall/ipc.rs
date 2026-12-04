//! System V IPC（消息队列、共享内存）相关系统调用。

#[allow(unused_imports)]
use super::*;

pub(super) fn message_queue_get(key: usize, flags: IpcFlags) -> SyscallResult<usize> {
    crate::ipc::message::open_queue(key, flags).map(MessageId::into_usize)
}

pub(super) fn message_queue_send(
    msqid: usize,
    msgtyp: i64,
    payload: &[u8],
    flags: MessageFlags,
) -> SyscallResult<()> {
    let message = Message::new(msgtyp, payload.to_vec())?;
    crate::ipc::message::send_message(MessageId(msqid), message, flags)
}

pub(super) fn message_queue_recv(
    msqid: usize,
    buf: &mut [u8],
    msgtyp: i64,
    flags: MessageFlags,
) -> SyscallResult<(i64, usize)> {
    let msg = crate::ipc::message::receive_message(MessageId(msqid), buf.len(), msgtyp, flags)?;
    let len = msg.payload.len();
    buf[..len].copy_from_slice(&msg.payload);
    Ok((msg.message_type, len))
}

pub(super) fn message_queue_ctl(
    msqid: usize,
    cmd: IpcControlCommand,
    buf: Option<&mut MessageQueueStat>,
) -> SyscallResult<()> {
    match cmd {
        IpcControlCommand::STAT => {
            let ds = buf.ok_or(PosixErrno::EFAULT)?;
            if let Some(stat) =
                crate::ipc::message::control_queue(MessageId(msqid), MessageQueueCommand::Stat)?
            {
                *ds = stat;
            }
            Ok(())
        }
        IpcControlCommand::SET => {
            let ds = buf.ok_or(PosixErrno::EFAULT)?;
            let attr = MessageQueueAttrs::from(&*ds);
            crate::ipc::message::control_queue(MessageId(msqid), MessageQueueCommand::Set(attr))?;
            Ok(())
        }
        IpcControlCommand::REMOVE_ID => {
            crate::ipc::message::control_queue(MessageId(msqid), MessageQueueCommand::Remove)?;
            Ok(())
        }
        _ => Err(PosixErrno::EINVAL),
    }
}

pub(super) fn shared_memory_get(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<usize> {
    crate::ipc::shared_memory::open_segment(key, size, flags).map(SharedMemoryId::into_usize)
}

pub(super) fn shared_memory_attach(
    shm_id: usize,
    addr: Option<usize>,
    flags: SharedMemoryAttachFlags,
) -> SyscallResult<usize> {
    crate::ipc::shared_memory::attach_segment(SharedMemoryId(shm_id), addr, flags)
}

pub(super) fn shared_memory_detach(addr: usize) -> SyscallResult<()> {
    crate::ipc::shared_memory::detach_segment(addr)
}

pub(super) fn shared_memory_ctl(
    shm_id: usize,
    cmd: IpcControlCommand,
    buf: Option<&mut SharedMemoryStat>,
) -> SyscallResult<()> {
    match cmd {
        IpcControlCommand::STAT => {
            let ds = buf.ok_or(PosixErrno::EFAULT)?;
            if let Some(stat) = crate::ipc::shared_memory::control_segment(
                SharedMemoryId(shm_id),
                SharedMemoryCommand::Stat,
            )? {
                *ds = stat;
            }
            Ok(())
        }
        IpcControlCommand::SET => {
            let ds = buf.ok_or(PosixErrno::EFAULT)?;
            let attr = SharedMemoryAttrs::from(&*ds);
            crate::ipc::shared_memory::control_segment(
                SharedMemoryId(shm_id),
                SharedMemoryCommand::Set(attr),
            )?;
            Ok(())
        }
        IpcControlCommand::REMOVE_ID => {
            crate::ipc::shared_memory::control_segment(
                SharedMemoryId(shm_id),
                SharedMemoryCommand::Remove,
            )?;
            Ok(())
        }
        _ => Err(PosixErrno::EINVAL),
    }
}
