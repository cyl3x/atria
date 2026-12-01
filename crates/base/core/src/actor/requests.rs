//! Questions that wait for a person: a daemon's call [asks](Asker::ask) and waits, the actor keeps
//! the question ([`Requests`]), shows it in its state, and answers it when the person does.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use tokio::sync::{mpsc, oneshot};

use super::PollNext;

/// The numbers of the requests a service has asked, kept across its runs so that no number is
/// used twice. Held by the service's config; cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct RequestIds(Arc<AtomicU64>);

impl RequestIds {
    /// The next number, from 1.
    fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed).saturating_add(1)
    }
}

/// Why an [ask](Asker::ask) got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAnswer<E> {
    /// The service refused it: the person did, or it was cancelled, or the service had no room.
    Refused(E),
    /// The service wasn't there to take it: it restarted, or its queue is full.
    Gone,
}

/// A question on its way to the actor, with the daemon call that waits for its answer.
pub struct Asked<Q, A, E> {
    question: Q,
    reply: oneshot::Sender<Result<A, E>>,
}

impl<Q, A, E> Asked<Q, A, E> {
    /// The question.
    pub const fn question(&self) -> &Q {
        &self.question
    }

    /// Ends the question with `why`, without keeping it.
    pub fn refuse(self, why: E) {
        // the caller may be gone, which leaves no one to tell
        self.reply.send(Err(why)).unwrap_or_default();
    }
}

impl<Q: fmt::Debug, A, E> fmt::Debug for Asked<Q, A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Asked")
            .field("question", &self.question)
            .finish_non_exhaustive()
    }
}

/// What reaches the actor of the daemon's calls.
#[derive(Debug)]
pub enum Incoming<Q, A, E> {
    /// A call asks a question: [`keep`](Requests::keep) it, or [`refuse`](Asked::refuse) it.
    Asked(Asked<Q, A, E>),
    /// A call that was kept gave up waiting: it is gone from [`pending`](Requests::pending), which
    /// the state may still show.
    Withdrawn,
}

/// The daemon's end: [`ask`](Self::ask) puts a question to the actor and waits for the answer.
/// Cheap to clone, and any thread.
pub struct Asker<Q, A, E> {
    asked: mpsc::Sender<Asked<Q, A, E>>,
}

impl<Q, A, E> Clone for Asker<Q, A, E> {
    fn clone(&self) -> Self {
        Self {
            asked: self.asked.clone(),
        }
    }
}

impl<Q, A, E> fmt::Debug for Asker<Q, A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Asker").finish_non_exhaustive()
    }
}

impl<Q, A, E> Asker<Q, A, E> {
    /// Puts `question` to the actor and waits for its answer, however long a person takes. A call
    /// that gives up (its future is dropped) withdraws the question.
    ///
    /// # Errors
    ///
    /// [`NoAnswer::Refused`] with the reason the actor gave, or [`NoAnswer::Gone`] when the actor
    /// didn't take the question.
    pub async fn ask(&self, question: Q) -> Result<A, NoAnswer<E>> {
        let (reply, answered) = oneshot::channel();
        self.asked
            .try_send(Asked { question, reply })
            .map_err(|_full_or_closed| NoAnswer::Gone)?;
        match answered.await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(why)) => Err(NoAnswer::Refused(why)),
            Err(_dropped) => Err(NoAnswer::Gone),
        }
    }
}

struct Pending<Q, A, E> {
    id: u64,
    question: Q,
    reply: oneshot::Sender<Result<A, E>>,
}

/// The questions an actor holds for a person, oldest first, each with the call that waits for it.
/// A work stream ([`PollNext`]) of [`Incoming`]; a run's end drops the questions, which their
/// calls see as [`NoAnswer::Gone`].
pub struct Requests<Q, A, E> {
    incoming: mpsc::Receiver<Asked<Q, A, E>>,
    ids: RequestIds,
    cap: usize,
    pending: Vec<Pending<Q, A, E>>,
}

impl<Q, A, E> fmt::Debug for Requests<Q, A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Requests")
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl<Q, A, E> Requests<Q, A, E> {
    /// The two ends: the daemon's, and the actor's, which keeps at most `cap` questions and takes
    /// numbers from `ids`.
    #[must_use]
    pub fn new(ids: &RequestIds, cap: usize) -> (Asker<Q, A, E>, Self) {
        // room beyond `cap`, so a burst reaches `keep`, which refuses what is over, instead of
        // failing the daemon's send
        let (asked, incoming) = mpsc::channel(cap.max(1).saturating_mul(2));
        (
            Asker { asked },
            Self {
                incoming,
                ids: ids.clone(),
                cap,
                pending: Vec::new(),
            },
        )
    }

    /// Keeps `asked`, numbering it, unless `cap` questions are kept already: it is refused with
    /// `over_cap` then.
    pub fn keep(&mut self, asked: Asked<Q, A, E>, over_cap: E) {
        if self.pending.len() >= self.cap {
            asked.refuse(over_cap);
            return;
        }
        self.pending.push(Pending {
            id: self.ids.next(),
            question: asked.question,
            reply: asked.reply,
        });
    }

    /// The questions kept, oldest first, with their numbers.
    pub fn pending(&self) -> impl Iterator<Item = (u64, &Q)> {
        self.pending
            .iter()
            .map(|pending| (pending.id, &pending.question))
    }

    /// Answers question `id` with what `answer` makes of it; `None` leaves it asked. Whether it
    /// was answered: `false` when there is no such question, or `answer` returned `None`.
    pub fn answer_with(&mut self, id: u64, answer: impl FnOnce(&Q) -> Option<A>) -> bool {
        let Some(position) = self.pending.iter().position(|pending| pending.id == id) else {
            return false;
        };
        let Some(answer) = self
            .pending
            .get(position)
            .and_then(|pending| answer(&pending.question))
        else {
            return false;
        };
        let pending = self.pending.remove(position);
        pending.reply.send(Ok(answer)).unwrap_or_default();
        true
    }

    /// Ends question `id` with `why`; whether there was one.
    pub fn refuse(&mut self, id: u64, why: E) -> bool {
        let Some(position) = self.pending.iter().position(|pending| pending.id == id) else {
            return false;
        };
        self.pending
            .remove(position)
            .reply
            .send(Err(why))
            .unwrap_or_default();
        true
    }

    /// Ends each question `which` says yes to with `why`.
    pub fn refuse_where(&mut self, mut which: impl FnMut(&Q) -> bool, why: E)
    where
        E: Clone,
    {
        let (refused, kept) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|pending| which(&pending.question));
        self.pending = kept;
        for pending in refused {
            pending.reply.send(Err(why.clone())).unwrap_or_default();
        }
    }

    /// Ends every question with `why`.
    pub fn refuse_all(&mut self, why: E)
    where
        E: Clone,
    {
        self.refuse_where(|_| true, why);
    }
}

impl<Q, A, E> PollNext for Requests<Q, A, E> {
    type Item = Incoming<Q, A, E>;
    const CLOSED_ENDS: bool = true;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // a call that gave up: the sender hears its receiver go
        if let Some(position) = self
            .pending
            .iter_mut()
            .position(|pending| pending.reply.poll_closed(cx).is_ready())
        {
            self.pending.remove(position);
            return Poll::Ready(Some(Incoming::Withdrawn));
        }
        self.incoming
            .poll_recv(cx)
            .map(|asked| asked.map(Incoming::Asked))
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    type Pair = (
        Asker<&'static str, u32, &'static str>,
        Requests<&'static str, u32, &'static str>,
    );

    fn pair(cap: usize) -> Pair {
        Requests::new(&RequestIds::default(), cap)
    }

    async fn next(
        requests: &mut Requests<&'static str, u32, &'static str>,
    ) -> Incoming<&'static str, u32, &'static str> {
        timeout(Duration::from_secs(5), poll_fn(|cx| requests.poll_next(cx)))
            .await
            .unwrap()
            .unwrap()
    }

    async fn kept(
        requests: &mut Requests<&'static str, u32, &'static str>,
        cap_reason: &'static str,
    ) {
        let Incoming::Asked(asked) = next(requests).await else {
            panic!("a question");
        };
        requests.keep(asked, cap_reason);
    }

    #[tokio::test]
    async fn a_question_is_kept_numbered_and_answered() {
        let (asker, mut requests) = pair(4);
        let asking = tokio::spawn(async move { asker.ask("name?").await });
        kept(&mut requests, "full").await;
        assert_eq!(requests.pending().collect::<Vec<_>>(), [(1, &"name?")]);
        assert!(
            !requests.answer_with(1, |_| None),
            "an answer that doesn't fit leaves it asked"
        );
        assert!(!requests.answer_with(9, |_| Some(0)), "no such question");
        assert!(requests.answer_with(1, |question| Some(u32::try_from(question.len()).unwrap())));
        assert_eq!(asking.await.unwrap(), Ok(5));
        assert_eq!(requests.pending().count(), 0);
    }

    #[tokio::test]
    async fn the_numbers_go_on_across_runs() {
        let ids = RequestIds::default();
        for expected in [1, 2] {
            let (asker, mut requests) = Requests::<&str, u32, &str>::new(&ids, 4);
            let asking = tokio::spawn(async move { asker.ask("again").await });
            kept(&mut requests, "full").await;
            assert_eq!(requests.pending().next().map(|(id, _)| id), Some(expected));
            drop(requests);
            assert_eq!(asking.await.unwrap(), Err(NoAnswer::Gone), "the run ended");
        }
    }

    #[tokio::test]
    async fn a_question_is_refused_and_a_refusal_reaches_the_caller() {
        let (asker, mut requests) = pair(4);
        let asking = tokio::spawn(async move { asker.ask("name?").await });
        kept(&mut requests, "full").await;
        assert!(requests.refuse(1, "canceled"));
        assert!(!requests.refuse(1, "canceled"), "once");
        assert_eq!(asking.await.unwrap(), Err(NoAnswer::Refused("canceled")));
    }

    #[tokio::test]
    async fn a_question_over_the_cap_is_refused_and_the_rest_stay() {
        let (asker, mut requests) = pair(1);
        let first = tokio::spawn({
            let asker = asker.clone();
            async move { asker.ask("first").await }
        });
        kept(&mut requests, "full").await;
        let second = tokio::spawn(async move { asker.ask("second").await });
        kept(&mut requests, "full").await;
        assert_eq!(second.await.unwrap(), Err(NoAnswer::Refused("full")));
        assert_eq!(requests.pending().count(), 1);
        assert!(requests.answer_with(1, |_| Some(1)));
        assert_eq!(first.await.unwrap(), Ok(1));
    }

    #[tokio::test]
    async fn refuse_where_ends_the_questions_it_names() {
        let (asker, mut requests) = pair(4);
        let askers: Vec<_> = ["a", "b", "a"]
            .into_iter()
            .map(|question| {
                let asker = asker.clone();
                tokio::spawn(async move { asker.ask(question).await })
            })
            .collect();
        for _ in 0..3 {
            kept(&mut requests, "full").await;
        }
        requests.refuse_where(|question| *question == "a", "replaced");
        assert_eq!(requests.pending().collect::<Vec<_>>(), [(2, &"b")]);
        assert_eq!(
            futures_in_order(askers).await,
            [
                Some(Err(NoAnswer::Refused("replaced"))),
                None,
                Some(Err(NoAnswer::Refused("replaced")))
            ]
        );
    }

    /// The ends of the calls that have one by now, `None` for one that still waits.
    async fn futures_in_order(
        calls: Vec<tokio::task::JoinHandle<Result<u32, NoAnswer<&'static str>>>>,
    ) -> Vec<Option<Result<u32, NoAnswer<&'static str>>>> {
        let mut ended = Vec::new();
        for call in calls {
            ended.push(
                timeout(Duration::from_millis(50), call)
                    .await
                    .ok()
                    .map(Result::unwrap),
            );
        }
        ended
    }

    #[tokio::test]
    async fn a_caller_that_gives_up_withdraws_its_question() {
        let (asker, mut requests) = pair(4);
        let asking = tokio::spawn(async move { asker.ask("name?").await });
        kept(&mut requests, "full").await;
        asking.abort();
        assert!(matches!(next(&mut requests).await, Incoming::Withdrawn));
        assert_eq!(requests.pending().count(), 0);
    }

    #[tokio::test]
    async fn a_question_nobody_takes_is_gone() {
        let (asker, requests) = pair(1);
        drop(requests);
        assert_eq!(asker.ask("anyone?").await, Err(NoAnswer::Gone));
    }
}
