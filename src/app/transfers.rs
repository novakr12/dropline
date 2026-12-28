use super::*;

impl DroplineApp {
    /// Send the picked paths to the selected device, or queue them behind the transfer that is
    /// currently running so a second drop does not clobber the first one.
    pub(super) fn send_files_task(&mut self, paths: Vec<PathBuf>) -> Task<Message> {
        let Some(fp) = self.selected_fp.clone() else {
            self.set_toast("Select a device before sending files", true);
            return Task::none();
        };
        if self.active_transfer.as_ref().is_some_and(|t| !t.is_over()) {
            self.send_queue.push_back((fp, paths));
            let waiting = self.send_queue.len();
            self.set_toast(format!("Queued transfer ({waiting} waiting)"), false);
            return Task::none();
        }
        self.start_send_transfer(fp, paths)
    }

    pub(super) fn start_send_transfer(&mut self, fp: String, paths: Vec<PathBuf>) -> Task<Message> {
        let count = paths.len();
        let node = self.node.clone();
        Task::perform(
            async move {
                node.send_files(&fp, paths).await?;
                Ok(if count == 1 {
                    "Sent 1 file".to_string()
                } else {
                    format!("Sent {count} files")
                })
            },
            Message::ActionDone,
        )
    }

    pub(super) fn on_transfer_updated(&mut self, prog: TransferProgress) -> Task<Message> {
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
        if !over {
            return Task::none();
        }

        // Start the next queued drop as soon as the running transfer is done.
        if let Some((fp, paths)) = self.send_queue.pop_front() {
            return self.start_send_transfer(fp, paths);
        }
        Task::none()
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
