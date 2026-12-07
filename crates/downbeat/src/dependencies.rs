//! Dependencies: values the product provides, such as a database pool, that task functions take by
//! reference. Each is built lazily, once per process, the first time a task there asks for it.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::sync::OnceCell;

use crate::task::TaskError;

type Shared = Arc<dyn Any + Send + Sync>;
type Factory = Arc<dyn Fn() -> BoxFuture<'static, Result<Shared, String>> + Send + Sync>;

/// A dependency a task takes: its type, as `check` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dependency {
    pub(crate) type_id: TypeId,
    pub(crate) type_name: &'static str,
}

impl Dependency {
    /// The dependency on a value of type `T`; used by the code `#[task]` generates.
    #[doc(hidden)]
    pub fn of<T: Any>() -> Self {
        Dependency { type_id: TypeId::of::<T>(), type_name: type_name::<T>() }
    }
}

/// How to build one dependency, and its value once built in this process.
struct Provided {
    factory: Factory,
    type_name: &'static str,
    built: OnceCell<Shared>,
}

/// Each provided dependency, by its type.
#[derive(Default)]
pub struct Dependencies {
    provided: HashMap<TypeId, Provided>,
    /// Types provided more than once, for `check`: the last replaces the earlier.
    provided_twice: Vec<&'static str>,
}

impl std::fmt::Debug for Dependencies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.provided.values().map(|provided| provided.type_name).collect();
        f.debug_struct("Dependencies").field("provided", &names).finish_non_exhaustive()
    }
}

impl Dependencies {
    pub(crate) fn provide<T, F, Fut, E>(&mut self, factory: F)
    where
        T: Send + Sync + 'static,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
        E: Display,
    {
        let factory: Factory = Arc::new(move || {
            let built = factory();
            Box::pin(
                async move { built.await.map(|value| Arc::new(value) as Shared).map_err(|error| error.to_string()) },
            )
        });
        let provided = Provided { factory, type_name: type_name::<T>(), built: OnceCell::new() };
        if self.provided.insert(TypeId::of::<T>(), provided).is_some() {
            self.provided_twice.push(type_name::<T>());
        }
    }

    /// The types provided more than once.
    pub(crate) fn provided_twice(&self) -> &[&'static str] {
        &self.provided_twice
    }

    pub(crate) fn provides(&self, dependency: Dependency) -> bool {
        self.provided.contains_key(&dependency.type_id)
    }

    /// The value of type `T`, built on first use; used by the code `#[task]` generates.
    #[doc(hidden)]
    pub async fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, TaskError> {
        let Some(provided) = self.provided.get(&TypeId::of::<T>()) else {
            return Err(TaskError::msg(format!("the product does not provide {}", type_name::<T>())));
        };
        let shared = provided
            .built
            .get_or_try_init(|| (provided.factory)())
            .await
            .map_err(|error| TaskError::msg(format!("building {} failed: {error}", type_name::<T>())))?;
        Arc::clone(shared)
            .downcast::<T>()
            .map_err(|_| TaskError::msg(format!("{} was provided with another type", type_name::<T>())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn builds_each_dependency_once_on_first_use() {
        static BUILDS: AtomicUsize = AtomicUsize::new(0);
        let mut dependencies = Dependencies::default();
        dependencies.provide(|| async {
            BUILDS.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(42_u32)
        });
        assert_eq!(BUILDS.load(Ordering::SeqCst), 0);
        assert_eq!(*dependencies.get::<u32>().await.unwrap(), 42);
        assert_eq!(*dependencies.get::<u32>().await.unwrap(), 42);
        assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn names_a_missing_dependency() {
        let dependencies = Dependencies::default();
        let error = dependencies.get::<String>().await.unwrap_err();
        assert!(format!("{error:?}").contains("does not provide"));
    }
}
