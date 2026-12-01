use std::collections::HashMap;
use std::future::{self, Future};
use std::pin::Pin;

use cloneyard_api::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::Error;

type Reply = Pin<Box<dyn Future<Output = Answer> + Send>>;
type BoxedHandler = Box<dyn Fn(Value) -> Reply + Send + Sync>;
type TakeOver = Box<dyn FnOnce(Connection) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// What a handler answers, and what takes over the connection once the answer is out.
pub(crate) struct Answer {
    pub(crate) result: Result<Value, Error>,
    pub(crate) upgrade: Option<Upgrade>,
}

impl Answer {
    fn of(result: Result<Value, Error>) -> Self {
        Self {
            result,
            upgrade: None,
        }
    }
}

/// What a method added with [`Router::upgrade`] does with its connection after its response: the connection is its own from then on, and closes when it returns.
pub struct Upgrade(TakeOver);

impl Upgrade {
    #[must_use]
    pub fn new<F, Fut>(take_over: F) -> Self
    where
        F: FnOnce(Connection) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self(Box::new(move |connection| Box::pin(take_over(connection))))
    }

    pub(crate) async fn run(self, connection: Connection) {
        (self.0)(connection).await;
    }
}

/// The two halves of a connection that a method took over; the reader starts with whatever the client sent after its request.
pub struct Connection {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
}

/// An async function from params `P` to a result `R` or an error `E` of its own, such as `|(): ()| async { Ok(1) }`.
// `Fn` is the supertrait so that a closure passed as `impl Handler` gets its argument type from `P`.
pub trait Handler<P, R, E>: Fn(P) -> Self::Reply + Send + Sync + 'static {
    type Reply: Future<Output = Result<R, HandlerError<E>>> + Send + 'static;
}

impl<P, R, E, F, Fut> Handler<P, R, E> for F
where
    F: Fn(P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, HandlerError<E>>> + Send + 'static,
{
    type Reply = Fut;
}

/// How a handler of a method from `cloneyard-api` fails.
#[derive(Debug)]
pub enum HandlerError<E> {
    /// One of the method's own errors, which goes out with its code and its fields as data.
    Method(E),
    /// Any other failure, which goes out as this error object, usually [`Error::internal`].
    Rpc(Error),
}

impl<E: cloneyard_api::MethodError> HandlerError<E> {
    fn into_rpc(self) -> Error {
        match self {
            Self::Method(error) => Error::method(&error),
            Self::Rpc(error) => error,
        }
    }
}

#[derive(Default)]
pub struct Router {
    handlers: HashMap<String, BoxedHandler>,
}

impl Router {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `M`, whose handler takes its params and returns its result or one of its errors.
    #[must_use]
    pub fn handle<M: Method>(self, handler: impl Handler<M::Params, M::Result, M::Error>) -> Self {
        self.method(M::NAME, move |params| {
            let reply = handler(params);
            async move { reply.await.map_err(HandlerError::into_rpc) }
        })
    }

    /// Adds `M`, whose handler returns its result with what takes over the connection once the response is out, or one of its errors, after which the connection serves on.
    #[must_use]
    pub fn upgrade<M: Method>(
        mut self,
        handler: impl Handler<M::Params, (M::Result, Upgrade), M::Error>,
    ) -> Self {
        let handler = move |params: Value| -> Reply {
            match parse_params(params) {
                Ok(params) => {
                    let reply = handler(params);
                    Box::pin(async move {
                        match reply.await {
                            Ok((result, upgrade)) => match serde_json::to_value(result) {
                                Ok(value) => Answer {
                                    result: Ok(value),
                                    upgrade: Some(upgrade),
                                },
                                Err(error) => Answer::of(Err(Error::internal(error))),
                            },
                            Err(error) => Answer::of(Err(error.into_rpc())),
                        }
                    })
                }
                Err(error) => {
                    Box::pin(future::ready(Answer::of(Err(Error::invalid_params(error)))))
                }
            }
        };
        self.handlers.insert(M::NAME.to_owned(), Box::new(handler));
        self
    }

    /// The names of the methods this router answers, sorted.
    #[must_use]
    pub fn methods(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.handlers.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Adds a method whose params deserialize into `P`; a method without params takes `()`.
    #[must_use]
    pub fn method<P, R, F, Fut>(mut self, name: &str, handler: F) -> Self
    where
        P: DeserializeOwned,
        R: Serialize,
        F: Fn(P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, Error>> + Send + 'static,
    {
        let handler = move |params: Value| -> Reply {
            match parse_params(params) {
                Ok(params) => {
                    let reply = handler(params);
                    Box::pin(async move {
                        Answer::of(match reply.await {
                            Ok(result) => serde_json::to_value(result).map_err(Error::internal),
                            Err(error) => Err(error),
                        })
                    })
                }
                Err(error) => {
                    Box::pin(future::ready(Answer::of(Err(Error::invalid_params(error)))))
                }
            }
        };
        self.handlers.insert(name.to_owned(), Box::new(handler));
        self
    }

    pub(crate) async fn call(&self, method: &str, params: Option<Value>) -> Answer {
        tracing::debug!(method, "call");
        match self.handlers.get(method) {
            Some(handler) => handler(params.unwrap_or(Value::Null)).await,
            None => Answer::of(Err(Error::method_not_found(method))),
        }
    }
}

// Clients often send `[]` or `{}` to a method without params, which `()` accepts only as null.
fn parse_params<P: DeserializeOwned>(params: Value) -> Result<P, serde_json::Error> {
    let empty = params.as_array().is_some_and(Vec::is_empty)
        || params.as_object().is_some_and(Map::is_empty);
    match serde_json::from_value(params) {
        Err(error) if empty => serde_json::from_value(Value::Null).map_err(|_| error),
        parsed => parsed,
    }
}
