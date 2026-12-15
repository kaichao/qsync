mod common;

#[cfg(feature = "p6-noq")]
mod noq_backend;
#[cfg(feature = "p6-quinn")]
mod quinn_backend;
#[cfg(feature = "p6-s2n")]
mod s2n_backend;

#[cfg(any(
    all(feature = "p6-quinn", feature = "p6-noq"),
    all(feature = "p6-quinn", feature = "p6-s2n"),
    all(feature = "p6-noq", feature = "p6-s2n")
))]
compile_error!("enable only one P6 backend feature at a time");

pub fn run() -> anyhow::Result<()> {
    #[cfg(feature = "p6-quinn")]
    {
        common::run::<quinn_backend::QuinnBackend>()
    }
    #[cfg(feature = "p6-noq")]
    {
        common::run::<noq_backend::NoqBackend>()
    }
    #[cfg(feature = "p6-s2n")]
    {
        common::run::<s2n_backend::S2nBackend>()
    }
    #[cfg(not(any(feature = "p6-quinn", feature = "p6-noq", feature = "p6-s2n")))]
    {
        anyhow::bail!("no P6 backend feature enabled")
    }
}
