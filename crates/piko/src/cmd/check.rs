//! `piko check`: directory-name/`desc` consistency plus the `pacman -Qkk`-equivalent
//! file-vs-`ALPM-MTREE` comparison ([`piko_db::local::LocalPackage::verify_files`]). With
//! `--database`, the comparison of the entries with each other instead
//! ([`piko_db::solve::check_installed`]), as `pacman -Dk` does.
//!
//! # Several packages at a time
//!
//! A check hashes every file the package owns, so half of a serial run is a thread waiting for a
//! disk: over 1258 packages, 67 s of wall clock for 32 s of processor time. The packages are
//! therefore checked several at a time. `LocalDatabase` and `LocalPackage` are `Send + Sync` with
//! lock-free reads, so this needs no lock and no shared state.
//!
//! **Nothing is printed from a worker.** A worker renders its package's verdict into buffers. The
//! main thread writes them out afterwards, in database order. So two workers cannot interleave
//! their lines, and the order does not depend on which disk read finished first.

use std::{
    path::Path,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
};

use piko_db::{local::LocalDatabase, local::LocalPackage, resolve::PatternList};

use crate::{
    output::{emit, write_report},
    progress::{Row, StepList},
};

/// Checks each named package, printing every problem found and a final summary line.
///
/// A name that is not currently installed is reported to stderr. That is the same
/// continue-past-a-miss convention `piko files`/`piko info` use for more than one name. Such a
/// name was never checked, so it counts in neither of the summary's totals: "packages checked"
/// and "with problems". It still fails the command.
pub fn check_selected(
    db: &LocalDatabase,
    names: &[String],
    root: &Path,
    no_extract: &PatternList,
    out: &mut impl std::io::Write,
) -> ExitCode {
    // Resolved before any checking starts. A mistyped name is then reported at once, rather
    // than after a run that was never going to cover it.
    let mut packages = Vec::with_capacity(names.len());
    let mut missing = false;
    for name in names {
        match db.get_str(name) {
            Some(package) => packages.push(package),
            None => {
                crate::i18n::print_error!("cli-not-installed", name = name.to_string());
                missing = true;
            }
        }
    }

    let steplist = StepList::new();
    let row = steplist.counted(&crate::i18n::tr!("check-row"), packages.len());
    let checked = run_checks(&packages, root, no_extract, &row);
    row.finish_and_clear();

    let with_problems = print_checked(&steplist, &checked, out);
    let outcome = summary(packages.len(), with_problems, out);
    if missing { ExitCode::FAILURE } else { outcome }
}

/// Checks every installed package, printing a final summary line.
pub fn check_all(
    db: &LocalDatabase,
    root: &Path,
    no_extract: &PatternList,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let packages: Vec<&LocalPackage> = db.into_iter().collect();

    let steplist = StepList::new();
    let row = steplist.counted(&crate::i18n::tr!("check-row"), packages.len());
    let checked = run_checks(&packages, root, no_extract, &row);
    row.finish_and_clear();

    let with_problems = print_checked(&steplist, &checked, out);
    summary(packages.len(), with_problems, out)
}

/// Checks the database alone: each entry, then the entries against each other.
///
/// It reads no file of a package, so it takes about a second for a whole system.
pub fn check_database(db: &LocalDatabase, out: &mut impl std::io::Write) -> ExitCode {
    let found = match piko_db::solve::check_installed(db, &piko_db::Limits::default()) {
        Ok(found) => found,
        Err(error) => {
            crate::output::report(&error);
            return ExitCode::FAILURE;
        }
    };

    let mut problems = 0_usize;
    for package in db {
        problems = problems.saturating_add(check_entry(package, out, &mut std::io::stderr()));
    }
    for (_, error) in &found.unreadable_files {
        crate::output::report(&**error);
    }
    if !found.unreadable_desc.is_empty() {
        let names: Vec<String> =
            found.unreadable_desc.iter().map(|(name, _)| name.to_string()).collect();
        crate::i18n::print_warning!("check-relations-not-checked", packages = names.join(", "));
    }
    for each in &found.unsatisfied {
        let line = crate::i18n::tr!(
            "check-unsatisfied",
            package = each.package.to_string(),
            dependency = crate::output::escaped(&each.dependency)
        );
        emit!(out, "{line}");
    }
    for each in &found.conflicts {
        let line = crate::i18n::tr!(
            "check-conflict",
            package = each.package.to_string(),
            other = each.other.to_string(),
            conflict = crate::output::escaped(&each.conflict)
        );
        emit!(out, "{line}");
    }
    for each in &found.shared_files {
        let owners: Vec<String> = each.owners.iter().map(ToString::to_string).collect();
        let line = crate::i18n::tr!(
            "check-shared-file",
            path = piko_db::printable(&format!("/{}", each.path)),
            packages = owners.join(", ")
        );
        emit!(out, "{line}");
    }

    let problems = [
        problems,
        found.unreadable_files.len(),
        found.unsatisfied.len(),
        found.conflicts.len(),
        found.shared_files.len(),
    ]
    .into_iter()
    .fold(0, usize::saturating_add);
    // An unreadable `desc` is one of the problems of its entry. The second test keeps the exit code
    // right if the check of the entry ever accepts one that the other check refuses.
    if problems == 0 && found.unreadable_desc.is_empty() {
        return summary(db.len(), 0, out);
    }
    let line = crate::i18n::tr!("check-database-problems", total = db.len(), problems = problems);
    emit!(out, "{line}");
    ExitCode::FAILURE
}

/// One package's verdict, rendered and waiting to be printed.
struct Checked {
    /// What [`check`] wrote for the user, destined for stdout.
    out: Vec<u8>,
    /// What it wrote as an error, destined for stderr.
    err: Vec<u8>,
    failed: bool,
}

/// How many packages to check at a time.
///
/// The bound is the machine's parallelism. More threads than that would still gain on work
/// this I/O-bound. The gain is the kernel's read-ahead, not anything measurable here. And an
/// unbounded count would let a large database spawn a thread per package.
fn workers(packages: usize) -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(packages).max(1)
}

/// Checks every entry of `packages`, several at a time, and returns one verdict each in input
/// order.
///
/// Workers take their next package from a shared cursor, not from a fixed slice each. A
/// package's cost is the size of its file list. That ranges from a handful of files to
/// `linux-firmware`'s thousands, so a fixed split leaves most threads idle.
///
/// The calling thread is one of the workers. So when the system refuses a thread, the others, or
/// this one alone, check every package.
///
/// A worker that panicked is re-raised rather than absorbed. Nothing here can panic, so one
/// that did would be a bug. Absorbing it would turn that bug into a run that quietly checked
/// fewer packages than it reported.
fn run_checks(
    packages: &[&LocalPackage],
    root: &Path,
    no_extract: &PatternList,
    row: &Row,
) -> Vec<Checked> {
    let cursor = AtomicUsize::new(0);
    let worker = || {
        let mut mine = Vec::new();
        loop {
            // `fetch_add` hands each index to exactly one worker. Nothing else is shared
            // mutably, so `Relaxed` is the whole synchronisation needed. The results travel back
            // through `join`, which orders them.
            let index = cursor.fetch_add(1, Ordering::Relaxed);
            let Some(package) = packages.get(index) else { break };

            let mut out = Vec::new();
            let mut err = Vec::new();
            let failed = check(package, root, no_extract, &mut out, &mut err) == ExitCode::FAILURE;
            mine.push((index, Checked { out, err, failed }));
            row.inc(1);
        }
        mine
    };
    let collected: Vec<Vec<(usize, Checked)>> = std::thread::scope(|scope| {
        // `Scope::spawn` panics when the system refuses a thread. The first refusal ends the
        // iterator, because the next thread would be refused too.
        let handles: Vec<_> = (1..workers(packages.len()))
            .map_while(|_| std::thread::Builder::new().spawn_scoped(scope, worker).ok())
            .collect();
        let mine = worker();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
            .chain(std::iter::once(mine))
            .collect()
    });

    let mut verdicts: Vec<Option<Checked>> = (0..packages.len()).map(|_| None).collect();
    for (index, checked) in collected.into_iter().flatten() {
        if let Some(slot) = verdicts.get_mut(index) {
            *slot = Some(checked);
        }
    }
    verdicts.into_iter().flatten().collect()
}

/// Prints every verdict in order, and answers how many packages had a problem.
///
/// A verdict goes through `steplist.suspend`, but only when there is something to print.
/// `suspend` hides and redraws the row on every call, and most packages have nothing to say. A
/// call per package makes the spinner flicker on every one of a thousand-plus clean ones.
fn print_checked(steplist: &StepList, checked: &[Checked], out: &mut impl std::io::Write) -> usize {
    let mut with_problems = 0_usize;
    for package in checked {
        if package.failed {
            with_problems = with_problems.saturating_add(1);
        }
        if package.out.is_empty() && package.err.is_empty() {
            continue;
        }
        // Write failures are ignored here, as `CommitDriver::print_line` does. The final
        // summary's `emit!` call, right after this loop, is what catches a dead stdout.
        steplist.suspend(|| {
            let _ = out.write_all(&package.out);
            let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), &package.err);
        });
    }
    with_problems
}

fn summary(total: usize, with_problems: usize, out: &mut impl std::io::Write) -> ExitCode {
    if with_problems == 0 {
        emit!(out, "{}", crate::i18n::tr!("check-clean", total = total));
        ExitCode::SUCCESS
    } else {
        emit!(
            out,
            "{}",
            crate::i18n::tr!("check-problems", total = total, problems = with_problems)
        );
        ExitCode::FAILURE
    }
}

/// Checks one package, writing what the user should see to `out` and any error to `err`.
///
/// The two streams stay apart. `piko check > report` therefore still puts the errors on the
/// terminal.
fn check(
    package: &LocalPackage,
    root: &Path,
    no_extract: &PatternList,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> ExitCode {
    // An unreadable `files` is left to `verify_files` below, which reads it too and reports it.
    let mut failed = check_entry(package, out, err) > 0;

    match package.verify_files(root, no_extract) {
        Ok(None) => emit!(
            out,
            "{}",
            crate::i18n::tr!("check-no-mtree", package = package.name().to_string())
        ),
        Ok(Some(file_report)) => {
            for problem in file_report.problems.iter().filter(|problem| problem.is_error()) {
                let error = match problem.modes() {
                    Some((disk, package)) => crate::i18n::tr!(
                        "check-mode",
                        disk = disk.to_owned(),
                        package = package.to_owned()
                    ),
                    None => problem.error.to_string(),
                };
                emit!(
                    out,
                    "{}: {} ({})",
                    package.name(),
                    piko_db::printable_path(&problem.path),
                    crate::output::escaped(&error)
                );
            }
            let altered = file_report.altered_files();
            if altered > 0 {
                let line = crate::i18n::tr!(
                    "check-altered",
                    package = package.name().to_string(),
                    total = file_report.total,
                    altered = altered
                );
                emit!(out, "{line}");
            }
            failed = failed || altered > 0;
        }
        Err(error) => {
            write_report(err, &*error);
            failed = true;
        }
    }

    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// Checks what the entry of one package says of itself, and answers how many problems it has.
///
/// An unreadable `files` is not one of them: the caller reports it. A failed write is ignored
/// here, as in [`print_checked`], because the summary's `emit!` catches a dead stdout.
fn check_entry(
    package: &LocalPackage,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> usize {
    let mut problems = 0_usize;
    match package.check_consistency() {
        Ok(found) => {
            for item in &found {
                let _ = writeln!(out, "{}: {}", package.name(), crate::output::escaped(item));
            }
            problems = problems.saturating_add(found.len());
        }
        Err(error) => {
            write_report(err, &*error);
            problems = problems.saturating_add(1);
        }
    }
    if let Ok(files) = package.files() {
        for defect in files.defects() {
            let _ = writeln!(out, "{}: {}", package.name(), crate::output::escaped(defect));
        }
        if files.defects_dropped() > 0 {
            let line = crate::i18n::tr!(
                "check-defects-not-shown",
                package = package.name().to_string(),
                count = files.defects_dropped()
            );
            let _ = writeln!(out, "{line}");
        }
        problems =
            problems.saturating_add(files.defects().len()).saturating_add(files.defects_dropped());
    }
    problems
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A mode is named by its permission bits, the form `chmod` takes.
    #[test]
    fn a_mode_difference_names_both_modes() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("etc");
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        let meta = std::fs::metadata(&directory).unwrap();
        let db = piko_db::fixture::DbFixture::new();
        db.package("foo-1.0.0-1")
            .desc(piko_db::fixture::MINIMAL_DESC_V1)
            .files("%FILES%\netc/\n\n")
            .mtree(&format!(
                "#mtree\n./etc type=dir uid={} gid={} mode=700 time=1.0\n",
                meta.uid(),
                meta.gid()
            ))
            .build();
        let local = piko_db::local::LocalDatabase::open(db.path()).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let package = local.get_str("foo").unwrap();
        let code = check(package, root.path(), &PatternList::EMPTY, &mut out, &mut err);
        let out = String::from_utf8(out).unwrap();

        assert_eq!(code, ExitCode::FAILURE, "{out}");
        assert!(
            out.contains("foo: etc (permissions differ: 755 on disk, 700 in the package)"),
            "{out}"
        );
    }

    /// Each problem is a line that names its packages, and the summary counts them all. The defect
    /// of an entry is one of them. A path is escaped: the package chose it.
    #[test]
    fn a_database_check_names_and_counts_each_problem() {
        use piko_db::fixture::PackageSpec;
        let db = piko_db::fixture::DbFixture::new();
        let add = |package: PackageSpec, files: &str| {
            db.package(&package.entry()).desc(&package.local_desc()).files(files).build();
        };
        let shared = "%FILES%\netc/\netc/a\u{1b}b\n\n";
        add(PackageSpec::new("aaa", "1-1").depends(["gone>=2"]), shared);
        add(PackageSpec::new("bbb", "1-1").conflicts(["aaa<3"]), shared);
        let run = || {
            let local = LocalDatabase::open(db.path()).unwrap();
            let mut out = Vec::new();
            let code = check_database(&local, &mut out);
            (code, String::from_utf8(out).unwrap())
        };

        let (code, out) = run();
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(
            out,
            "aaa: requires gone>=2, which no installed package satisfies\n\
             bbb: conflicts with aaa (aaa<3)\n\
             /etc/a\\u{1b}b: owned by aaa, bbb\n\
             2 packages checked, 3 problems found\n"
        );

        add(PackageSpec::new("ccc", "1-1"), "%FILES%\nusr/bin/c\n\n");
        let (code, out) = run();
        assert_eq!(code, ExitCode::FAILURE);
        assert!(out.contains("ccc: "), "{out}");
        assert!(out.ends_with("3 packages checked, 4 problems found\n"), "{out}");
    }

    #[test]
    fn a_database_check_with_no_problem_succeeds() {
        let scenario = piko_db::fixture::Scenario::new()
            .installed(piko_db::fixture::PackageSpec::new("aaa", "1-1"))
            .build();
        let mut out = Vec::new();
        assert_eq!(check_database(scenario.local(), &mut out), ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(out).unwrap(), "1 package checked, no problems found\n");
    }

    /// A `files` defect that does not refuse the file is named, and fails the check.
    #[test]
    fn a_files_defect_is_named() {
        let db = piko_db::fixture::DbFixture::new();
        db.package("foo-1.0.0-1")
            .desc(piko_db::fixture::MINIMAL_DESC_V1)
            .files("%FILES%\nusr/bin/foo\n\n")
            .build();
        let local = piko_db::local::LocalDatabase::open(db.path()).unwrap();
        let package = local.get_str("foo").unwrap();
        let root = tempfile::tempdir().unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = check(package, root.path(), &PatternList::EMPTY, &mut out, &mut err);
        let out = String::from_utf8(out).unwrap();

        assert_eq!(code, ExitCode::FAILURE, "{out}");
        assert!(
            out.contains("foo: %FILES%: the parent directory of usr/bin/foo is not listed"),
            "{out}"
        );
    }
}
