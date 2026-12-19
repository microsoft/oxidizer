// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// An async operation from `In` to `Out`.
///
/// Implement this trait for a custom service. Use [`Execute`][crate::Execute] to wrap a
/// function or closure.
///
/// See the [crate documentation][crate] for examples and layer composition.
pub trait Service<In>: Send + Sync {
    /// The service output.
    type Out;

    /// Processes an input and returns an output.
    ///
    /// The returned future must implement [`Send`] for use on multithreaded async runtimes.
    ///
    /// # Examples
    ///
    /// ```
    /// use layered::Service;
    ///
    /// struct EchoService;
    ///
    /// impl Service<String> for EchoService {
    ///     type Out = String;
    ///
    ///     async fn execute(&self, input: String) -> Self::Out {
    ///         input
    ///     }
    /// }
    /// ```
    fn execute(&self, input: In) -> impl Future<Output = Self::Out> + Send;
}

impl<S, In> Service<In> for Box<S>
where
    S: Service<In>,
{
    type Out = S::Out;

    fn execute(&self, input: In) -> impl Future<Output = Self::Out> + Send {
        (**self).execute(input)
    }
}

impl<S, In> Service<In> for std::sync::Arc<S>
where
    S: Service<In>,
{
    type Out = S::Out;

    fn execute(&self, input: In) -> impl Future<Output = Self::Out> + Send {
        (**self).execute(input)
    }
}
