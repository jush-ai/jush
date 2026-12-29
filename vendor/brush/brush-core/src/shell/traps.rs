//! Trap handling for the shell.

use crate::{ExecutionParameters, ExecutionResult, ProcessGroupPolicy, error, traps::TrapSignal};

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Runs any exit steps for the shell.
    ///
    /// This currently includes invoking the `EXIT` trap handler, if any. If the handler
    /// exits the shell, its exit status becomes the shell's last exit status.
    pub async fn on_exit(&mut self) -> Result<(), error::Error> {
        self.run_exit_trap(&self.default_exec_params()).await?;
        Ok(())
    }

    /// Invokes the `EXIT` trap handler, if any, with `params`, those the shell's own commands
    /// ran with. If the handler exits the shell, returns the status it exits with, having made
    /// it the shell's last exit status.
    ///
    /// A shell that a signal stopped runs its handler too, as bash does, under the host that
    /// outlives the stop.
    pub async fn run_exit_trap(
        &mut self,
        params: &ExecutionParameters,
    ) -> Result<Option<u8>, error::Error> {
        if !self.traps.runs_at_exit() {
            return Ok(None);
        }

        let mut params = params.clone();
        // The trap is no part of a condition the shell's body was.
        params.suppress_errexit = false;
        let stopped = match self.execution_host.clone() {
            Some(host) if host.check().is_err() => {
                let Some(outliving) = host.after_stop() else {
                    return Ok(None);
                };
                self.set_execution_host(outliving, &mut params);
                Some(host)
            }
            _ => None,
        };

        let result = self.invoke_trap_handler(TrapSignal::Exit, &params).await;
        if let Some(host) = stopped {
            self.set_execution_host(host, &mut params);
        }

        let result = result?;
        if result.is_exit() {
            let status = result.exit_code.into();
            self.set_last_exit_status(status);
            Ok(Some(status))
        } else {
            Ok(None)
        }
    }

    /// Ends this subshell with its body's result as `end_subshell` does, after its own `EXIT`
    /// trap, which runs with `params`, those of the body, so that its output goes where the
    /// body's went. An `exit` in the trap gives the subshell's status, unless a signal stopped
    /// the subshell, which then gives it.
    pub(crate) async fn exit_subshell(
        &mut self,
        result: Result<ExecutionResult, error::Error>,
        params: &ExecutionParameters,
    ) -> ExecutionResult {
        let mut result = self.end_subshell(result, || params.try_stderr(self));
        if self.traps.runs_at_exit() {
            self.set_last_exit_status(result.exit_code.into());
            if let Ok(Some(status)) = self.run_exit_trap(params).await {
                result.exit_code = status.into();
            }
        }
        if let Some(status) = self.execution_host().and_then(|host| host.stop_status()) {
            result.exit_code = status.into();
        }
        result
    }

    /// Invokes the handler registered for `signal`, if any.
    ///
    /// Behavior varies by signal type:
    ///
    /// * **Per-signal recursion guard** — each trap guards against its own self-recursion, but
    ///   different traps *can* fire from within each other's handlers (matching bash semantics).
    ///
    /// * **Inheritance** — in functions and subshells, some traps are only inherited when the
    ///   corresponding shell option is enabled (e.g. `errtrace` / `set -E` for `ERR`, `functrace` /
    ///   `set -T` for `DEBUG`/`RETURN`).
    ///
    /// * **`$?` preservation** — `last_exit_status` is saved before and restored after the handler
    ///   runs so the trap does not clobber the status that triggered it.
    ///
    /// # Arguments
    ///
    /// * `signal`: Signal to run handler for.
    ///
    /// * `params`: Execution parameters to use for handler.
    pub async fn invoke_trap_handler(
        &mut self,
        signal: TrapSignal,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // Per-signal self-recursion guard: don't re-enter a trap that is
        // already being handled. Different traps *can* fire from each
        // other's handlers (e.g. ERR inside EXIT, EXIT inside ERR).
        if self.call_stack().is_trap_signal_active(signal) {
            return Ok(ExecutionResult::success());
        }

        // Don't fire traps that have been explicitly suppressed (e.g. DEBUG
        // during programmable completion).
        if self.call_stack().is_trap_delivery_suppressed() {
            return Ok(ExecutionResult::success());
        }

        // In functions and subshells, some traps are only inherited when the
        // corresponding option is enabled.
        if (self.in_function() || self.is_subshell())
            && !self.is_trap_inherited_in_current_scope(signal)
        {
            return Ok(ExecutionResult::success());
        }

        let Some(handler) = self.traps.get_handler(signal).cloned() else {
            return Ok(ExecutionResult::success());
        };

        let mut params = params.clone();
        params.process_group_policy = ProcessGroupPolicy::SameProcessGroup;

        // The guard leaves the handler, restoring `$?`, once this finishes -- or is cancelled.
        self.enter_trap_handler(signal, Some(&handler))
            .run_string(&handler.command, &handler.source_info, &params)
            .await
    }

    /// Returns whether the given trap signal is inherited in the current
    /// function or subshell scope.
    fn is_trap_inherited_in_current_scope(&self, signal: TrapSignal) -> bool {
        match signal {
            TrapSignal::Err => self.options().shell_functions_inherit_err_trap,
            TrapSignal::Debug | TrapSignal::Return => {
                self.options()
                    .shell_functions_inherit_debug_and_return_traps
            }
            // EXIT and system signals are always inherited — i.e. their visibility is
            // not gated by errtrace/functrace options. (The actual trap *state* for
            // subshells is managed separately via `Shell::clone`.)
            TrapSignal::Exit | TrapSignal::Signal(_) => true,
        }
    }
}
