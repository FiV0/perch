//! `perch --roll-back-schema`
//!
//! Takes the cache back to the schema main has, undoing what this build's
//! migrations added over it: the walkthroughs table, and the walkthroughs
//! in it. Main refuses a cache newer than its own schema, so a cache this
//! build has opened has to come back before main's Perch can open it
//! again. This build's Perch migrates it forward again the next time it
//! opens it. Quit Perch first.

use perch_cache::{roll_back, RolledBack};

pub fn run(args: &[String]) {
    if !args.is_empty() {
        eprintln!("usage: perch --roll-back-schema");
        std::process::exit(2);
    }
    let Some(path) = perch_core::config::db_path() else {
        eprintln!("error: no data dir");
        std::process::exit(1);
    };
    if !path.exists() {
        println!("No cache at {}; nothing to roll back.", path.display());
        return;
    }
    match roll_back(&path) {
        Ok(RolledBack::Done { from, to }) => println!(
            "Rolled the cache at {} back from schema {from} to {to}. Its walkthroughs are gone; \
             this branch's Perch adds them back, empty, the next time it opens the cache.",
            path.display()
        ),
        Ok(RolledBack::Nothing { at }) => println!(
            "The cache at {} is at schema {at}; nothing to roll back.",
            path.display()
        ),
        Err(error) => {
            eprintln!("error: {error}");
            if error.is_locked() {
                eprintln!("Perch has the cache open. Quit it, and run this again.");
            }
            std::process::exit(1);
        }
    }
}
