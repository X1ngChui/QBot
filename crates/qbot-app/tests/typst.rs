//! Drawing pictures in a process of its own, with the real `qbot` binary as that process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use qbot_tools::{TypesetError, Typesetter};
use qbot_typst::{Renderer, RendererSettings};

/// Compiles until it is stopped: each loop is within what Typst allows, the four of them are not.
const ENDLESS: &str = "#for a in range(100000) { for b in range(100000) { for c in range(100000) { \
                       let x = a + b + c } } }";
/// Wants two gigabytes.
const HUNGRY: &str = "#let s = \"0123456789\" * 200000000\n#s.len()";

/// One test at a time: they start processes, and one of them counts the processes.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn renderer(timeout: Duration) -> Renderer {
    Renderer::new(
        env!("CARGO_BIN_EXE_qbot").into(),
        RendererSettings {
            timeout,
            ..RendererSettings::default()
        },
    )
}

/// The drawing processes this test process has now.
fn children() -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path().join("stat")).ok())
        .filter(|stat| {
            // After the name in parentheses: the state, then the parent.
            stat.rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().nth(1))
                .is_some_and(|parent| parent == std::process::id().to_string())
        })
        .count()
}

#[tokio::test]
async fn sources_are_drawn_and_errors_come_back_whole() {
    let _alone = ALONE.lock().await;
    let renderer = renderer(Duration::from_secs(30));
    let png = renderer
        .draw("= \u{9762}\u{79EF}\n$ S = \"\u{957F}\" times b $")
        .await
        .unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let Err(TypesetError::Source(errors)) = renderer.draw("fine\n#nope").await else {
        panic!("it cannot compile");
    };
    assert_eq!(errors[0].line, Some(2));
    // The process sees none of our environment.
    let Err(TypesetError::Source(errors)) = renderer.draw("#sys.inputs.at(\"PATH\")").await else {
        panic!("there are no inputs");
    };
    assert!(errors[0].message.contains("PATH"));
}

#[tokio::test]
async fn an_endless_source_is_killed_and_the_next_one_is_drawn() {
    let _alone = ALONE.lock().await;
    let renderer = renderer(Duration::from_secs(2));
    let began = Instant::now();
    // More at once than there are slots: each is stopped, and none keeps its slot.
    let (a, b, c) = tokio::join!(
        renderer.draw(ENDLESS),
        renderer.draw(ENDLESS),
        renderer.draw(ENDLESS)
    );
    for result in [a, b, c] {
        assert_eq!(result, Err(TypesetError::TooSlow { seconds: 2 }));
    }
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    // A run that is cancelled takes its drawing with it.
    let cancelled = tokio::time::timeout(Duration::from_millis(500), renderer.draw(ENDLESS)).await;
    assert!(cancelled.is_err());
    for _ in 0..100 {
        if children() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(children(), 0, "no process is left behind");
    let after = Renderer::new(
        env!("CARGO_BIN_EXE_qbot").into(),
        RendererSettings::default(),
    );
    assert!(after.draw("$ x $").await.is_ok());
}

#[tokio::test]
async fn a_source_that_wants_all_memory_is_stopped_by_the_limit() {
    let _alone = ALONE.lock().await;
    let result = renderer(Duration::from_secs(60)).draw(HUNGRY).await;
    assert!(matches!(result, Err(TypesetError::Died(_))), "{result:?}");
}

#[tokio::test]
async fn a_program_that_cannot_start_is_not_the_sources_fault() {
    let _alone = ALONE.lock().await;
    let renderer = Renderer::new("/no/such/program".into(), RendererSettings::default());
    assert!(matches!(
        renderer.draw("x").await,
        Err(TypesetError::Unavailable(_))
    ));
}
