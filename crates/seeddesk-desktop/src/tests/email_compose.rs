// The feature fixture supplies controlled reader answers; this adapter uses the
// real pipe checkpoints, delta responses and rollback, without an installed app.
pub(super) struct EmailPipe(PipeExchange);
impl EmailPipe {
    pub(super) fn restored(state: DesktopState) -> Self {
        Self(PipeExchange::restored(state))
    }

    fn exchange(
        &mut self,
        event: DesktopEvent,
        answer: impl FnOnce(BrokerRequest) -> DesktopResponse,
    ) -> DesktopAction {
        let request = WireRequest::event(event, Default::default(), DesktopChanges::default());
        let request = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let super::Completed::Request(completed) =
            super::complete_request(&mut self.0.held, request).unwrap()
        else {
            panic!("one pipe request")
        };
        let super::CompletedRequest { request, answering } = *completed;
        let response = answer(request);
        let response =
            super::wire_response(&mut self.0.held, response, answering, Vec::new()).unwrap();
        let response = serde_json::from_slice(&serde_json::to_vec(&response).unwrap()).unwrap();
        let WireResponse::Updated {
            changes, action, ..
        } = response
        else {
            panic!("one delta proposal")
        };
        let mut proposed = self.0.broker_view.clone();
        changes
            .write_answer_into(&mut proposed, &self.0.broker_composed)
            .unwrap();
        self.0.broker_composed = ComposedOutputs::of(&proposed);
        self.0.broker_view = proposed.for_generation();
        action
    }

    pub(super) fn event(&mut self, event: DesktopEvent) -> DesktopAction {
        self.exchange(event, |request| {
            super::handle_request(request, &DesktopPolicy::default())
        })
    }

    pub(super) fn propose(
        &mut self,
        action: impl FnOnce(&mut DesktopState) -> DesktopAction,
    ) -> DesktopAction {
        self.exchange(DesktopEvent::StateChanged, |request| {
            let BrokerRequest::Event { mut state, .. } = request else {
                panic!("event")
            };
            let action = action(&mut state);
            DesktopResponse::Updated {
                state,
                action,
                samples: Vec::new(),
            }
        })
    }

    pub(super) fn export(&mut self) -> DesktopState {
        let super::Completed::Exported(private) =
            super::complete_request(&mut self.0.held, WireRequest::Export).unwrap()
        else {
            panic!("export")
        };
        let mut state = self.0.broker_view.clone();
        state.generation_state = private;
        state.into()
    }

    pub(super) fn discard(&mut self) {
        assert!(matches!(
            super::complete_request(&mut self.0.held, WireRequest::DiscardAnswer).unwrap(),
            super::Completed::Discarded
        ));
    }
}
