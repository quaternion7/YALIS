use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio::{runtime::Runtime, task::JoinHandle};
use yalis_service::*;
pub(super) struct ClientNetwork {
    runtime: Runtime,
    handle: ConnectionHandle,
    task: JoinHandle<Result<()>>,
    route: Arc<Mutex<String>>,
}
impl ClientNetwork {
    pub fn start(
        config: PilotConfig,
        log: EventLog,
        quality: Arc<QualityMonitor>,
        features: Arc<FeatureHub>,
        interactions: Arc<InteractionHub>,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (controller, handle) = runtime
            .block_on(async {
                if let Some(settings) = &config.multi {
                    ConnectionController::bind_coordinated_client(
                        settings,
                        ([0, 0, 0, 0], PILOT_CLIENT_PORT).into(),
                        config.credentials,
                    )
                } else {
                    ConnectionController::bind(
                        &config.settings,
                        ([0, 0, 0, 0], PILOT_CLIENT_PORT).into(),
                        config.credentials,
                    )
                }
            })
            .map_err(io::Error::other)?;
        handle.connect()?;
        let route = Arc::new(Mutex::new("Host".into()));
        let observed = route.clone();
        let executable = std::env::current_exe()?;
        let coordinated = config.multi.is_some();
        let task=runtime.spawn(controller.run(move|link,mut cancel| {
            let executable=executable.clone();let route=observed.clone();let log=log.clone();let quality=quality.clone();let features=features.clone();let interactions=interactions.clone();
            async move {
                *route.lock().unwrap()="Host".into();
                let mut session=tokio::select!{_=cancel.wait_for(|v|*v)=>return Ok(()),result=async{let spec=WorkerSpec{executable,mode:WorkerMode::Native};if coordinated{ClientSession::start_coordinated(link,spec).await}else{ClientSession::start(link,spec).await}}=>result?};
                session.set_log(log.clone());session.set_quality(quality);session.set_features(features);session.set_interactions(interactions);
                let mut state=session.route_status();*route.lock().unwrap()=(*state.borrow_and_update()).into();let changed=tokio::spawn(async move{while state.changed().await.is_ok(){*route.lock().unwrap()=(*state.borrow_and_update()).into();}});
                let result=session.run_until(async{let _=cancel.wait_for(|v|*v).await;}).await;
                changed.abort();let diagnostics=session.diagnostics().await;
                if !diagnostics.trim().is_empty(){log.event("destination_diagnostic",diagnostics);}
                if let Err(error)=&result{log.event("destination_fault",error.to_string());}result
            }
        }));
        Ok(Self {
            runtime,
            handle,
            task,
            route,
        })
    }
    pub fn status(&self) -> (ConnectionStatus, String) {
        (self.handle.status(), self.route.lock().unwrap().clone())
    }
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    pub fn stop(&mut self) -> io::Result<()> {
        let _ = self.handle.stop();
        self.runtime
            .block_on(yalis_service::finish_controller(&mut self.task))
            .map_err(io::Error::other)
    }
}
impl Drop for ClientNetwork {
    fn drop(&mut self) {
        let _ = self.handle.stop();
        self.task.abort();
    }
}
