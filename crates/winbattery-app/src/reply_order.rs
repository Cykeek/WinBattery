#[derive(Default)]
pub(crate) struct ReplyOrder {
    epoch: u64,
    pub(crate) action_error: Option<String>,
}

impl ReplyOrder {
    pub(crate) fn begin(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    pub(crate) fn accepts(&self, epoch: u64) -> bool {
        epoch == self.epoch
    }

    pub(crate) fn finish_action(&mut self, epoch: u64, error: Option<String>) -> bool {
        if !self.accepts(epoch) {
            return false;
        }
        self.action_error = error;
        true
    }
}

#[cfg(test)]
#[path = "tests/reply_order.rs"]
mod tests;
