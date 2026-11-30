#[cfg(test)]
macro_rules! define_supervisor_tests {
    ($req_ty:ty, $resp_ty:ty, $settings_ty:ty, $ignore_msg:literal) => {
        #[tokio::test]
        async fn supervisor_cancellation_closes_queue_without_loading() {
            let (sender, receiver) = tokio::sync::mpsc::channel(8);
            let cancel = tokio_util::sync::CancellationToken::new();
            cancel.cancel();
            SUPERVISOR
                .supervise(
                    receiver,
                    cancel,
                    <$settings_ty>::default(),
                    std::time::Duration::from_secs(300),
                    run_job_boxed,
                )
                .await;
            assert!(sender.is_closed());
        }

        #[test]
        fn queue_is_bounded_and_disconnected_replies_do_not_panic() {
            use $crate::adapters::native_engine_common::SupervisorJob as Job;
            let (sender, _receiver) = tokio::sync::mpsc::channel::<Job<$req_ty, $resp_ty>>(8);
            for _ in 0..8 {
                let (reply, _) = std::sync::mpsc::sync_channel(1);
                assert!(
                    sender
                        .try_send(Job {
                            request: None,
                            reply
                        })
                        .is_ok()
                );
            }
            let (reply, _) = std::sync::mpsc::sync_channel(1);
            assert!(
                sender
                    .try_send(Job {
                        request: None,
                        reply
                    })
                    .is_err()
            );
        }

        #[tokio::test]
        #[ignore = $ignore_msg]
        async fn idle_unloads_and_next_request_reloads() {
            use $crate::adapters::native_engine_common::SupervisorJob as Job;
            let (sender, receiver) = tokio::sync::mpsc::channel(8);
            let cancel = tokio_util::sync::CancellationToken::new();
            let token = cancel.clone();
            let supervisor = tokio::spawn(SUPERVISOR.supervise(
                receiver,
                token,
                <$settings_ty>::default(),
                std::time::Duration::from_millis(100),
                run_job_boxed,
            ));
            for _ in 0..2 {
                let (reply, response) = std::sync::mpsc::sync_channel(1);
                sender
                    .send(Job {
                        request: None,
                        reply,
                    })
                    .await
                    .unwrap();
                let result = tokio::task::spawn_blocking(move || response.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(result.is_ok(), "{result:?}");
                assert!(is_available());
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    while is_available() {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap();
            }
            cancel.cancel();
            supervisor.await.unwrap();
            assert!(sender.is_closed());
        }
    };
}
#[cfg(test)]
pub(crate) use define_supervisor_tests;
