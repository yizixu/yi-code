use agent_client_protocol::v1::schema::StopReason;
use anyhow::Result;
use std::sync::mpsc;
use tokio::io::duplex;
use uuid::Uuid;
use yi_session::{
    Event, Input,
    worker::{Delivery, Posted, Record, Request, Worker, relay},
};

#[tokio::test]
async fn second_frontend_replays_the_first_turn_without_resending_it() -> Result<()> {
    let mut worker = Worker::new()?;
    let (events, output) = async_channel::unbounded();
    let id = Uuid::new_v4();
    let post = Posted {
        display: "检查".into(),
        notification: false,
        images: vec![],
        message: Some(id),
        group: None,
        steer: None,
        at: chrono::Utc::now(),
    };
    let (requests, inbox) = async_channel::unbounded();
    let (deliveries, received) = async_channel::unbounded::<Delivery>();
    let (ack, detached) = mpsc::channel();
    let (client, mut server) = duplex(64);
    let first = async {
        requests
            .send(Request::Send(
                Input::Prompt("检查".into(), Default::default()),
                Some(Box::new(post)),
            ))
            .await?;
        let delivery = received.recv().await?;
        assert!(!delivery.previous);
        assert!(matches!(
            delivery.record,
            Record::Finished(Event::End(StopReason::EndTurn), _)
        ));
        requests.send(Request::Send(Input::Cancel, None)).await?;
        requests.send(Request::Park).await?;
        Ok(())
    };
    tokio::try_join!(
        worker.attached(&mut server, &output, |input| {
            if let Input::Prompt(text, _) = input {
                assert_eq!(text, "检查");
                events.try_send(Event::End(StopReason::EndTurn)).unwrap();
            }
            true
        }),
        relay(client, inbox, &deliveries, ack),
        first,
    )?;
    detached.try_recv()?;
    let (client, mut server) = duplex(64);
    let (requests, inbox) = async_channel::unbounded();
    let (ack, detached) = mpsc::channel();
    requests.send(Request::Detach).await?;
    tokio::try_join!(
        worker.attached(&mut server, &output, |_| panic!("回放时重复发送")),
        relay(client, inbox, &deliveries, ack),
    )?;
    detached.try_recv()?;
    let posted = received.try_recv()?;
    assert!(
        posted.previous
            && matches!(posted.record, Record::Posted(post) if post.message == Some(id))
    );
    let finished = received.try_recv()?;
    assert!(finished.previous && matches!(finished.record, Record::Finished(Event::End(_), _)));
    let idle = received.try_recv()?;
    assert!(!idle.previous && matches!(idle.record, Record::Idle));
    assert!(received.is_empty());
    Ok(())
}
