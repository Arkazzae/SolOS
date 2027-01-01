//! MPEG ring producers are ordinary, preemptible guest functions. Their saved
//! HLE caller is separate from ThreadMan and GE/IRQ callback frames, so normal
//! guest I/O and waits can schedule other threads while a producer runs.
use super::{HleCall, Kernel, KernelError, MPEG_CALLBACK_RETURN};
use crate::{
    Cpu, Memory,
    mpeg::{GuestCallback, MpegCall},
};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Frame {
    context: Cpu,
    action: GuestCallback,
    call: HleCall,
    callback_depth: usize,
    function_depth: usize,
}
impl Kernel {
    pub(super) fn record_hle_call(&mut self, call: HleCall) {
        if let Some(count) = self.call_counts.get_mut(&(call.library.clone(), call.nid)) {
            *count += 1;
        } else {
            self.call_counts.insert((call.library.clone(), call.nid), 1);
        }
        if self.calls.len() == 256 {
            self.calls.pop_front();
        }
        self.calls.push_back(call);
    }
    fn launch_mpeg_callback(cpu: &mut Cpu, context: &Cpu, action: GuestCallback) {
        *cpu = context.clone();
        cpu.r[4..7].copy_from_slice(&action.args);
        cpu.r[25] = action.entry;
        cpu.r[28] = action.gp;
        cpu.r[31] = MPEG_CALLBACK_RETURN;
        cpu.jump(action.entry);
    }
    pub(super) fn begin_mpeg_callback(
        &mut self,
        cpu: &mut Cpu,
        action: GuestCallback,
        call: HleCall,
    ) -> Result<(), KernelError> {
        if action.thread != self.current || self.mpeg_frames.contains_key(&self.current) {
            return Err(KernelError::State(
                "MPEG callback overlaps an active caller",
            ));
        }
        let frame = Frame {
            context: cpu.clone(),
            action,
            call,
            callback_depth: self
                .callback_frames
                .iter()
                .filter(|f| f.thread == self.current)
                .count(),
            function_depth: self.function_frames.get(&self.current).map_or(0, Vec::len),
        };
        Self::launch_mpeg_callback(cpu, &frame.context, action);
        self.mpeg_frames.insert(self.current, frame);
        Ok(())
    }
    pub fn handle_mpeg_callback_return(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let frame = self
            .mpeg_frames
            .get(&self.current)
            .ok_or(KernelError::State(
                "MPEG callback returned without a caller",
            ))?;
        if self
            .callback_frames
            .iter()
            .filter(|f| f.thread == self.current)
            .count()
            != frame.callback_depth
            || self.function_frames.get(&self.current).map_or(0, Vec::len) != frame.function_depth
        {
            return Err(KernelError::State(
                "MPEG return bypassed a nested guest callback/function",
            ));
        }
        let next = if self.mpeg.callback_pending(frame.action.token, self.current) {
            // On error the original callback is never re-executed. The CPU
            // remains at this trampoline, with the typed continuation intact.
            self.mpeg.complete_callback(
                frame.action.token,
                self.current,
                cpu.r[2] as i32,
                memory,
            )?
        } else {
            // Delete/Finish from another thread retired this exact token. A
            // later ring/context allocation cannot inherit the old return.
            MpegCall::Return { value: 0x80618009 }
        };
        match next {
            MpegCall::GuestCallback(action) => {
                let frame = self.mpeg_frames.get_mut(&self.current).unwrap();
                frame.action = action;
                Self::launch_mpeg_callback(cpu, &frame.context, action);
            }
            MpegCall::Return { value } => {
                let mut frame = self.mpeg_frames.remove(&self.current).unwrap();
                *cpu = frame.context;
                cpu.clear_reservation();
                cpu.r[2] = value;
                frame.call.result = value;
                self.record_hle_call(frame.call);
            }
        }
        Ok(())
    }
}
