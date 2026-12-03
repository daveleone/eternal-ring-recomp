//! EE kernel syscall names, for messages.

/// Indexed by syscall number. Names follow the SDK's; `RFU` numbers are
/// reserved (or not documented).
const NAMES: [&str; 128] = [
    "RFU000",
    "ResetEE",
    "SetGsCrt",
    "RFU003",
    "Exit",
    "RFU005",
    "LoadExecPS2",
    "ExecPS2",
    "RFU008",
    "RFU009",
    "AddSbusIntcHandler",
    "RemoveSbusIntcHandler",
    "Interrupt2Iop",
    "SetVTLBRefillHandler",
    "SetVCommonHandler",
    "SetVInterruptHandler",
    "AddIntcHandler",
    "RemoveIntcHandler",
    "AddDmacHandler",
    "RemoveDmacHandler",
    "_EnableIntc",
    "_DisableIntc",
    "_EnableDmac",
    "_DisableDmac",
    "_SetAlarm",
    "_ReleaseAlarm",
    "_iEnableIntc",
    "_iDisableIntc",
    "_iEnableDmac",
    "_iDisableDmac",
    "_iSetAlarm",
    "_iReleaseAlarm",
    "CreateThread",
    "DeleteThread",
    "StartThread",
    "ExitThread",
    "ExitDeleteThread",
    "TerminateThread",
    "iTerminateThread",
    "DisableDispatchThread",
    "EnableDispatchThread",
    "ChangeThreadPriority",
    "iChangeThreadPriority",
    "RotateThreadReadyQueue",
    "_iRotateThreadReadyQueue",
    "ReleaseWaitThread",
    "iReleaseWaitThread",
    "GetThreadId",
    "ReferThreadStatus",
    "iReferThreadStatus",
    "SleepThread",
    "WakeupThread",
    "_iWakeupThread",
    "CancelWakeupThread",
    "iCancelWakeupThread",
    "SuspendThread",
    "_iSuspendThread",
    "ResumeThread",
    "iResumeThread",
    "JoinThread",
    "SetupThread",
    "SetupHeap",
    "EndOfHeap",
    "RFU063",
    "CreateSema",
    "DeleteSema",
    "SignalSema",
    "iSignalSema",
    "WaitSema",
    "PollSema",
    "iPollSema",
    "ReferSemaStatus",
    "iReferSemaStatus",
    "RFU073",
    "SetOsdConfigParam",
    "GetOsdConfigParam",
    "GetGsHParam",
    "GetGsVParam",
    "SetGsHParam",
    "SetGsVParam",
    "CreateEventFlag",
    "DeleteEventFlag",
    "SetEventFlag",
    "iSetEventFlag",
    "ClearEventFlag",
    "iClearEventFlag",
    "WaitEventFlag",
    "PollEventFlag",
    "iPollEventFlag",
    "ReferEventFlagStatus",
    "iReferEventFlagStatus",
    "GetEntryAddress",
    "EnableIntcHandler",
    "DisableIntcHandler",
    "EnableDmacHandler",
    "DisableDmacHandler",
    "KSeg0",
    "EnableCache",
    "DisableCache",
    "GetCop0",
    "FlushCache",
    "RFU101",
    "CpuConfig",
    "iGetCop0",
    "iFlushCache",
    "RFU105",
    "iCpuConfig",
    "SifStopDma",
    "SetCPUTimerHandler",
    "SetCPUTimer",
    "SetOsdConfigParam2",
    "GetOsdConfigParam2",
    "GsGetIMR",
    "GsPutIMR",
    "SetPgifHandler",
    "SetVSyncFlag",
    "SetSyscall",
    "_print",
    "SifDmaStat",
    "SifSetDma",
    "SifSetDChain",
    "SifSetReg",
    "SifGetReg",
    "ExecOSD",
    "Deci2Call",
    "PSMode",
    "MachineType",
    "GetMemorySize",
];

/// The name of syscall `num`. Negative numbers are the variants for
/// interrupt handlers; most are named with an `i` in front.
pub fn name(num: i32) -> String {
    let Some(&base) = NAMES.get(num.unsigned_abs() as usize) else {
        return "unknown".into();
    };
    if num >= 0 || base.starts_with('i') || base.starts_with("_i") {
        base.into()
    } else if let Some(rest) = base.strip_prefix('_') {
        format!("_i{rest}")
    } else {
        format!("i{base}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(name(60), "SetupThread");
        assert_eq!(name(122), "SifGetReg");
        assert_eq!(name(-26), "_iEnableIntc");
        assert_eq!(name(-104), "iFlushCache");
        assert_eq!(name(-119), "iSifSetDma");
        assert_eq!(name(-67), "iSignalSema");
        assert_eq!(name(200), "unknown");
    }
}
