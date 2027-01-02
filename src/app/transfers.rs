use super::*;

impl DroplineApp {
    fn has_active_send(&self) -> bool {
        !self.active_sends.is_empty()
            || self.in_flight_send_gen.is_some()
            || self
                .active_transfer
                .as_ref()
                .is_some_and(|t| t.direction == TransferDirection::Send && !t.is_over())
    }

    /// Send the picked paths to the selected device, or queue them behind the outgoing transfer
    /// that is currently running so a second drop does not clobber the first one.
    pub(super) fn send_files_task(&mut self, paths: Vec<PathBuf>) -> Task<Message> {
        let Some(fp) = self.selected_fp.clone() else {
            self.set_toast("Select a device before sending files", true);
            return Task::none();
        };
        if self.has_active_send() {
            self.send_queue.push_back((fp, paths));
            let waiting = self.send_queue.len();
            self.set_toast(format!("Queued transfer ({waiting} waiting)"), false);
            return Task::none();
        }
        self.start_send_transfer(fp, paths)
    }

    pub(super) fn start_send_transfer(&mut self, fp: String, paths: Vec<PathBuf>) -> Task<Message> {
        self.next_send_gen = self.next_send_gen.wrapping_add(1);
        let generation = self.next_send_gen;
        self.in_flight_send_gen = Some(generation);
        let node = self.node.clone();
        Task::perform(
            async move {
                let saved = node.send_files(&fp, paths).await?;
                let count = saved.len();
                Ok(if count == 1 {
                    "Sent 1 file".to_string()
                } else {
                    format!("Sent {count} files")
                })
            },
            move |result| Message::SendFinished { generation, result },
        )
    }

    pub(super) fn on_send_finished(
        &mut self,
        generation: u64,
        result: Result<String, String>,
    ) -> Task<Message> {
        match result {
            Ok(msg) => self.set_toast(msg, false),
            Err(err) => self.set_toast(err, true),
        }
        if self.in_flight_send_gen == Some(generation) {
            self.in_flight_send_gen = None;
            if self.active_sends.is_empty()
                && let Some((fp, paths)) = self.send_queue.pop_front()
            {
                return self.start_send_transfer(fp, paths);
            }
        }
        Task::none()
    }

    pub(super) fn on_transfer_updated(&mut self, prog: TransferProgress) -> Task<Message> {
        let over = prog.is_over();
        let is_send = prog.direction == TransferDirection::Send;
        if is_send {
            if over {
                self.active_sends.remove(&prog.transfer_id);
            } else {
                self.active_sends.insert(prog.transfer_id.clone());
            }
        }
        // Every photo of a backup is a transfer of its own, so a backup is told apart by its device.
        let shown_is_other = self.active_transfer.as_ref().is_some_and(|shown| {
            let same = shown.transfer_id == prog.transfer_id
                || (shown.backup && prog.backup && shown.peer_name == prog.peer_name);
            !shown.is_over() && !same
        });
        if !shown_is_other {
            self.show_transfer(prog);
        }
        if !is_send || !over || !self.active_sends.is_empty() {
            return Task::none();
        }

        self.in_flight_send_gen = None;
        // Start the next queued drop as soon as no outgoing transfer is left running.
        if let Some((fp, paths)) = self.send_queue.pop_front() {
            return self.start_send_transfer(fp, paths);
        }
        Task::none()
    }

    /// A lost event may have been the last one of a transfer, so forget the running ones. Those
    /// still alive come back with their next progress event.
    pub(super) fn on_node_events_lost(&mut self) -> Task<Message> {
        self.active_sends.clear();
        if self.active_transfer.as_ref().is_some_and(|t| !t.is_over()) {
            self.active_transfer = None;
            self.transfer_started = None;
        }
        if !self.has_active_send()
            && let Some((fp, paths)) = self.send_queue.pop_front()
        {
            return self.start_send_transfer(fp, paths);
        }
        Task::none()
    }

    fn show_transfer(&mut self, prog: TransferProgress) {
        let over = prog.is_over();
        if !over {
            if prog.bytes_done > 0 {
                let same_id = self
                    .transfer_started
                    .as_ref()
                    .is_some_and(|(id, _)| id == &prog.transfer_id);
                if !same_id {
                    self.transfer_started = Some((prog.transfer_id.clone(), Instant::now()));
                }
            } else if self
                .transfer_started
                .as_ref()
                .is_some_and(|(id, _)| id != &prog.transfer_id)
            {
                self.transfer_started = None;
            }
        } else {
            self.transfer_started = None;
        }
        if !prog.finished || over {
            self.active_transfer = Some(prog);
        }
    }

    pub(super) fn on_cancel_transfer(&mut self, id: String) -> Task<Message> {
        let node = self.node.clone();
        Task::perform(
            async move {
                node.cancel_transfer(&id).await;
                Ok("Cancelling transfer…".to_string())
            },
            Message::ActionDone,
        )
    }

    pub(super) fn on_clear_send_queue(&mut self) -> Task<Message> {
        if self.send_queue.is_empty() {
            return Task::none();
        }
        let dropped = self.send_queue.len();
        self.send_queue.clear();
        self.set_toast(
            if dropped == 1 {
                "Cleared 1 queued transfer".to_string()
            } else {
                format!("Cleared {dropped} queued transfers")
            },
            false,
        );
        Task::none()
    }
}
