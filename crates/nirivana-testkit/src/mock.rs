//! Scripted [`IpcClient`] that records every request and replays scripted
//! replies and events.

use std::collections::VecDeque;
use std::time::Duration;

use nirivana_ipc::niri_ipc::{Event, Request, Response};
use nirivana_ipc::{Error, IpcClient, PollEvent};

/// A scripted [`IpcClient`] for unit tests.
///
/// Every request is recorded so tests can assert on the actions issued.
/// Replies are popped from a scripted queue (defaulting to `Response::Handled`);
/// events are popped from a scripted queue and `None` once exhausted.
pub struct MockIpc {
    requests: Vec<Request>,
    replies: VecDeque<Result<Response, Error>>,
    events: VecDeque<Result<Event, Error>>,
    subscribed: bool,
    /// When drained, `poll_event` reports `TimedOut` instead of `Eof`,
    /// simulating a live stream that has simply gone quiet (timeout tests).
    stays_open: bool,
}

impl Default for MockIpc {
    fn default() -> Self {
        Self::new()
    }
}

impl MockIpc {
    /// A mock with empty scripts.
    pub fn new() -> Self {
        Self {
            requests: Vec::new(),
            replies: VecDeque::new(),
            events: VecDeque::new(),
            subscribed: false,
            stays_open: false,
        }
    }

    /// Keep the simulated event stream open after events are exhausted, so
    /// [`IpcClient::poll_event`] reports [`PollEvent::TimedOut`] instead of the
    /// stream ending.
    pub fn stays_open(&mut self) {
        self.stays_open = true;
    }

    /// Append a scripted reply, served to the next [`Self::request`] call.
    pub fn push_reply(&mut self, reply: Result<Response, Error>) {
        self.replies.push_back(reply);
    }

    /// Append a scripted successful reply.
    pub fn reply(&mut self, response: Response) {
        self.push_reply(Ok(response));
    }

    /// Append a scripted event, served to the next [`IpcClient::next_event`] call.
    pub fn push_event(&mut self, event: Result<Event, Error>) {
        self.events.push_back(event);
    }

    /// Append a scripted successful event.
    pub fn event(&mut self, event: Event) {
        self.push_event(Ok(event));
    }

    /// All requests issued so far, in order.
    pub fn requests(&self) -> &[Request] {
        &self.requests
    }

    /// Whether the event stream was requested.
    pub fn is_subscribed(&self) -> bool {
        self.subscribed
    }
}

impl IpcClient for MockIpc {
    fn request(&mut self, request: Request) -> Result<Response, Error> {
        self.requests.push(request);
        if let Some(reply) = self.replies.pop_front() {
            reply
        } else {
            Ok(Response::Handled)
        }
    }

    fn subscribe(&mut self) -> Result<(), Error> {
        self.requests.push(Request::EventStream);
        self.subscribed = true;
        Ok(())
    }

    fn next_event(&mut self) -> Result<Option<Event>, Error> {
        if !self.subscribed {
            return Err(Error::Socket("not subscribed to the event stream".into()));
        }
        if let Some(event) = self.events.pop_front() {
            event.map(Some)
        } else {
            Ok(None)
        }
    }

    fn poll_event(&mut self, _timeout: Duration) -> Result<PollEvent, Error> {
        if !self.subscribed {
            return Err(Error::Socket("not subscribed to the event stream".into()));
        }
        if let Some(event) = self.events.pop_front() {
            event.map(PollEvent::Event)
        } else if self.stays_open {
            Ok(PollEvent::TimedOut)
        } else {
            Ok(PollEvent::Eof)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_ipc::niri_ipc::{Event, Request, Response, Workspace};

    #[test]
    fn records_requests_and_replays_replies() {
        let mut mock = MockIpc::new();
        mock.reply(Response::Workspaces(vec![Workspace {
            id: 1,
            idx: 1,
            name: None,
            output: Some("eDP-1".into()),
            is_urgent: false,
            is_active: true,
            is_focused: true,
            active_window_id: None,
        }]));

        let response = mock.request(Request::Workspaces).unwrap();
        assert!(matches!(response, Response::Workspaces(_)));
        assert_eq!(mock.requests().len(), 1);
        assert!(matches!(mock.requests()[0], Request::Workspaces));
    }

    #[test]
    fn defaults_replies_to_handled() {
        let mut mock = MockIpc::new();
        let response = mock.request(Request::EventStream).unwrap();
        assert!(matches!(response, Response::Handled));
    }

    #[test]
    fn replays_scripted_events_then_eof() {
        let mut mock = MockIpc::new();
        mock.subscribe().unwrap();
        mock.event(Event::WorkspacesChanged { workspaces: vec![] });
        mock.event(Event::WindowsChanged { windows: vec![] });

        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WorkspacesChanged { .. })
        ));
        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WindowsChanged { .. })
        ));
        assert!(mock.next_event().unwrap().is_none());
    }

    #[test]
    fn refuses_events_before_subscribe() {
        let mut mock = MockIpc::new();
        assert!(mock.next_event().is_err());
    }
}
