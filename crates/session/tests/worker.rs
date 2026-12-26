use agent_client_protocol::v1::schema::StopReason;
use anyhow::Result;
use std::sync::mpsc;
use tokio::io::duplex;
use uuid::Uuid;
use yi_session::{
    Event, Input, Phase, Session,
    worker::{Delivery, Posted, Record, Request, Worker, relay, turn::Turn},
};

#[tokio::test]
async fn second_frontend_replays_the_first_turn_without_resending_it() -> Result<()> {
    let mut worker = Worker::new()?;
    let (events, output) = async_channel::unbounded();
    let id = Uuid::new_v4();
    let post = Posted::new("检查".into(), Some((id, false)), None, None);
    let (mut session, inbox, ack) = Session::connected(Uuid::new_v4());
    session.phase = Phase::Idle;
    let (deliveries, received) = async_channel::unbounded::<Delivery>();
    let (client, mut server) = duplex(64);
    let first = async {
        assert!(session.send(Input::Prompt("检查".into(), Default::default()), Some(post))?);
        assert_eq!(session.active_messages(), &[id]);
        let delivery = received.recv().await?;
        assert!(!delivery.previous);
        assert!(matches!(
            delivery.record,
            Record::Finished(Event::End(StopReason::EndTurn), _)
        ));
        session.apply(&delivery, std::iter::empty());
        assert!(!session.send(Input::Cancel, None)?);
        session.connection().unwrap().detach(true);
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
    assert!(
        session
            .connection()
            .unwrap()
            .wait_detached(std::time::Instant::now())
    );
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
            && matches!(&posted.record, Record::Posted(post) if post.message == Some(id))
    );
    let mut other = Session::new(Phase::Connecting);
    let mut turn = Turn::default();
    assert!(!turn.apply(&mut other, posted));
    let finished = received.try_recv()?;
    assert!(finished.previous && matches!(finished.record, Record::Finished(Event::End(_), _)));
    assert!(!turn.apply(&mut other, finished));
    assert_eq!(other.phase, Phase::Connecting);
    assert_eq!(other.reply_status("s", id), session.reply_status("s", id));
    let idle = received.try_recv()?;
    assert!(!idle.previous && matches!(idle.record, Record::Idle));
    assert!(!turn.apply(&mut other, idle));
    assert_eq!(other.phase, Phase::Idle);
    assert!(received.is_empty());
    Ok(())
}
