//! The settings record: who m8r is on its host, and what m8r does for the account that it
//! manages.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        errors,
        settings::{self as record, Changes, Limit, Managed},
    },
};
use serial_test::serial;

use crate::support::Sandbox;

/// An account for m8r to manage: its home and m8r's data directory are in the sandbox, and
/// neither is there yet. People reach m8r at an address that's no name for the record.
fn managed(sandbox: &Sandbox, username: &str) -> Managed {
    reached_at(sandbox, username, "http://m8r.example.com")
}

/// The same, where people reach m8r at `url`.
fn reached_at(sandbox: &Sandbox, username: &str, url: &str) -> Managed {
    Managed {
        username: username.to_string(),
        home: sandbox.path("home"),
        shell: sandbox.shell(),
        data: sandbox.path("data"),
        url: url.to_string(),
    }
}

/// Where the account's key pair is: the directory, the private key and the public key.
fn key_files(account: &Managed) -> (PathBuf, PathBuf, PathBuf) {
    let dir = account.home.join(".ssh");
    (
        dir.clone(),
        dir.join("id_ed25519"),
        dir.join("id_ed25519.pub"),
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn modes(account: &Managed) -> (u32, u32, u32) {
    let (dir, private, public) = key_files(account);
    (mode(&dir), mode(&private), mode(&public))
}

fn username(name: &str) -> Changes {
    Changes {
        username: Some(name.to_string()),
        ..Changes::default()
    }
}

fn dotfiles_repo(source: &str) -> Changes {
    Changes {
        dotfiles_repo: Some(source.to_string()),
        ..Changes::default()
    }
}

fn repos_dir(dir: &str) -> Changes {
    Changes {
        repos_dir: Some(dir.to_string()),
        ..Changes::default()
    }
}

fn fqdn(name: &str) -> Changes {
    Changes {
        fqdn: Some(name.to_string()),
        ..Changes::default()
    }
}

/// A change of the memory limit: to none, as the API's `null` says it, or to `limit`.
fn memory_limit_gb(limit: Option<Limit>) -> Changes {
    Changes {
        memory_limit_gb: Some(limit),
        ..Changes::default()
    }
}

fn text(limit: &str) -> Option<Limit> {
    Some(Limit::Text(limit.to_string()))
}

/// What a file of the data directory says, or none with no such file.
fn file_says(account: &Managed, name: &str) -> Option<String> {
    fs::read_to_string(account.data.join(name)).ok()
}

/// What the three files of the data directory say: `username`, `fqdn`, `memory_limit_gb`.
fn files_say(account: &Managed) -> [Option<String>; 3] {
    ["username", "fqdn", "memory_limit_gb"].map(|name| file_says(account, name))
}

/// Three lines, as `files_say` gives them.
fn lines(username: &str, fqdn: &str, memory_limit_gb: &str) -> [Option<String>; 3] {
    [username, fqdn, memory_limit_gb].map(|line| (!line.is_empty()).then(|| format!("{line}\n")))
}

/// `ssh-keygen` as m8r starts it: of the environment it gets the `PATH` and nothing else, so
/// it knows no home but the sandbox's, and no agent.
fn ssh_keygen() -> Command {
    let mut command = Command::new("ssh-keygen");
    command
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)));
    command
}

/// A key pair as `ssh-keygen` makes it, in the account's home, where the record has none.
fn make_key(account: &Managed, comment: &str) {
    let (dir, private, _) = key_files(account);
    fs::create_dir_all(dir).unwrap();
    let made = ssh_keygen()
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(private)
        .output()
        .unwrap();
    assert!(made.status.success(), "ssh-keygen made no key");
}

/// The kind of a public key and the key itself, without its comment.
fn key_of(public: &str) -> Vec<&str> {
    public.split_whitespace().take(2).collect()
}

/// Whether a line of the private key is in `text`. A test never prints the key.
fn has_private_key(text: &str, private: &str) -> bool {
    text.contains("PRIVATE KEY")
        || private
            .lines()
            .any(|line| line.len() > 16 && text.contains(line))
}

#[tokio::test]
#[serial]
async fn the_record_is_one_row() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    // It's there from the start, and it says where the clones are.
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(
        (
            settings.id,
            settings.username.as_str(),
            settings.dotfiles_repo.as_str(),
            settings.repos_dir.as_str(),
            settings.ssh_public_key.as_str(),
            settings.ssh_private_key.as_str(),
            settings.fqdn.as_str(),
            settings.memory_limit_gb,
        ),
        (1, "", "", "~/git", "", "", "", None)
    );

    // The table takes no other row, and the row takes no other id.
    let mut second = record::ActiveModel::new();
    second.id = Set(2);
    assert!(second.insert(db).await.is_err());
    for sql in [
        "INSERT INTO settings (username) VALUES ('other')",
        "INSERT INTO settings (id) VALUES (0)",
        "UPDATE settings SET id = 2",
        // A memory limit is a number of GB that's 1 or more, and an FQDN is never null.
        "UPDATE settings SET memory_limit_gb = 0",
        "UPDATE settings SET memory_limit_gb = -1",
        "UPDATE settings SET fqdn = NULL",
    ] {
        assert!(db.execute_unprepared(sql).await.is_err(), "{sql}");
    }
    assert_eq!(record::Entity::find().count(db).await.unwrap(), 1);

    // A database that's emptied has the record as a new one does.
    let changed = record::Model::change(db, None, repos_dir("/srv/clones")).await;
    assert_eq!(changed.unwrap().unwrap().record.repos_dir, "/srv/clones");
    let limited = Changes {
        fqdn: Some("m8r.example.com".to_string()),
        ..memory_limit_gb(Some(Limit::Number(8)))
    };
    let changed = record::Model::change(db, None, limited).await.unwrap();
    assert_eq!(changed.unwrap().record.memory_limit_gb, Some(8));
    let again = record::Model::reset(db).await.unwrap();
    assert_eq!((again.id, again.repos_dir.as_str()), (1, "~/git"));
    assert_eq!((again.fqdn.as_str(), again.memory_limit_gb), ("", None));
    assert_eq!(record::Entity::find().count(db).await.unwrap(), 1);
}

#[tokio::test]
#[serial]
async fn each_field_has_its_check() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let save = |changes: Changes| async move {
        let saved = record::Model::change(db, None, changes).await;
        saved.unwrap().map(|saved| saved.record)
    };
    let longest = "a".repeat(32);

    // A username is the name of a Unix account. Blank says none.
    for name in ["gns", "_svc", "dev-1", "a_b9", "m8r", &longest, ""] {
        assert_eq!(save(username(name)).await.unwrap().username, name, "{name}");
    }
    assert_eq!(save(username(" gns ")).await.unwrap().username, "gns");
    let too_long = "a".repeat(33);
    for name in [
        "Gns", "1abc", "-x", "a b", "a.b", "user$", "root:x", "ü", "a/b", &too_long,
    ] {
        let problem = save(username(name)).await.unwrap_err();
        assert_eq!(
            problem,
            "A username is the name of a Unix account: a lowercase letter or _ first, then \
             lowercase letters, digits, _ and -, and 32 characters at most.",
            "{name}"
        );
    }

    // A dotfiles repo is one word for `git clone`, which git can't take for an option.
    for source in [
        "git@git.example.com:you/dotfiles.git",
        "https://git.example.com/you/dotfiles",
        "ssh://git@git.example.com:2222/you/dotfiles.git",
        "/srv/git/dotfiles.git",
        "",
    ] {
        let saved = save(dotfiles_repo(source)).await.unwrap();
        assert_eq!(saved.dotfiles_repo, source, "{source}");
    }
    let spaced = save(dotfiles_repo(" git@git.example.com:you/dotfiles.git\n")).await;
    assert_eq!(
        spaced.unwrap().dotfiles_repo,
        "git@git.example.com:you/dotfiles.git"
    );
    for source in [
        "-oProxyCommand=id",
        "--upload-pack=id",
        "two words",
        "a\nb",
        "a\tb",
    ] {
        let problem = save(dotfiles_repo(source)).await.unwrap_err();
        assert!(
            problem.starts_with("A dotfiles repo is what `git clone` takes, such as "),
            "{source}: {problem}"
        );
    }

    // A repos dir says its whole place, so it's one directory wherever m8r starts.
    for dir in ["~/git", "~", "~/", "/srv/clones", "/"] {
        assert_eq!(save(repos_dir(dir)).await.unwrap().repos_dir, dir, "{dir}");
    }
    assert_eq!(save(repos_dir(" ~/src ")).await.unwrap().repos_dir, "~/src");
    for dir in [
        "",
        "  ",
        "git",
        "./git",
        "../git",
        "~other/git",
        "~git",
        "src/~",
        "~/a\nb",
    ] {
        let problem = save(repos_dir(dir)).await.unwrap_err();
        assert_eq!(
            problem,
            "A repos dir says its whole place: it starts with ~/ or with /, such as ~/git.",
            "{dir}"
        );
    }

    // An FQDN is a host name and nothing more. It's kept lowercase, and blank says none.
    let parts = ["a".repeat(63), "b".repeat(63), "c".repeat(63)].join(".");
    let longest_name = format!("{parts}.{}", "d".repeat(61));
    assert_eq!(longest_name.len(), 253);
    for name in [
        "m8r.example.com",
        "a.b",
        "m8r-2.example.co.uk",
        "1.example.com",
        "0x1.example.com",
        "m8r.example.x1",
        "xn--mnchen-3ya.example",
        &longest_name,
        "",
    ] {
        assert_eq!(save(fqdn(name)).await.unwrap().fqdn, name, "{name}");
    }
    for name in [" M8R.Example.COM ", "m8r.example.com\n"] {
        assert_eq!(save(fqdn(name)).await.unwrap().fqdn, "m8r.example.com");
    }
    assert_eq!(save(fqdn("  ")).await.unwrap().fqdn, "");
    let too_long_name = format!("{parts}.{}", "d".repeat(62));
    let long_part = format!("{}.example.com", "a".repeat(64));
    for name in [
        // A scheme, a port, a path, and what else an address can have.
        "https://m8r.example.com",
        "//m8r.example.com",
        "m8r.example.com:443",
        "m8r.example.com/",
        "m8r.example.com/mcp",
        "m8r.example.com?x=1",
        "dev@m8r.example.com",
        // A blank inside.
        "m8r example.com",
        "m8r.\texample.com",
        "m8r.example.com\nother.example.com",
        // No dot, and a part with nothing in it.
        "localhost",
        "m8r",
        ".example.com",
        "m8r..example.com",
        "m8r.example.com.",
        // What a part can't have, or can't start or end with.
        "m8r_1.example.com",
        "münchen.example",
        "*.example.com",
        "-m8r.example.com",
        "m8r-.example.com",
        // An address is no name, and neither is what a browser reads as one.
        "192.168.1.10",
        "[2001:db8::1]",
        "2001:db8::1",
        "m8r.example.123",
        "127.0.0.0x1",
        "1.2.3.0x7f",
        "example.0x1",
        "m8r.example.0x",
        // Too long: a part, and the whole name.
        &long_part,
        &too_long_name,
    ] {
        let problem = save(fqdn(name)).await.unwrap_err();
        assert_eq!(
            problem,
            "An FQDN is a host name and nothing more, such as m8r.example.com: parts of \
             letters, digits and hyphens with dots between them, and 253 characters at most. \
             It has no scheme, no port and no path, and it's no address.",
            "{name}"
        );
    }
    assert_eq!(record::Model::get(db).await.unwrap().fqdn, "");

    // A memory limit GB is a whole number from 1 to 99999: the API's number, or the digits
    // of the page's field.
    for (limit, gb) in [
        (Some(Limit::Number(1)), Some(1)),
        (Some(Limit::Number(99_999)), Some(99_999)),
        (text("16"), Some(16)),
        (text(" 24\n"), Some(24)),
        (text("0032"), Some(32)),
        (text("99999"), Some(99_999)),
        // No value: the API's `null`, and the page's blank field.
        (None, None),
        (text("8"), Some(8)),
        (text(""), None),
        (Some(Limit::Number(8)), Some(8)),
        (text("  "), None),
    ] {
        let saved = save(memory_limit_gb(limit.clone())).await.unwrap();
        assert_eq!(saved.memory_limit_gb, gb, "{limit:?}");
    }
    save(memory_limit_gb(Some(Limit::Number(8)))).await.unwrap();
    for limit in [
        Limit::Number(0),
        Limit::Number(-1),
        Limit::Number(100_000),
        Limit::Number(i64::MAX),
        Limit::Fraction(1.5),
        Limit::Fraction(8.0),
        Limit::Text("0".to_string()),
        Limit::Text("-8".to_string()),
        Limit::Text("+8".to_string()),
        Limit::Text("1.5".to_string()),
        Limit::Text("8 GB".to_string()),
        Limit::Text("8G".to_string()),
        Limit::Text("1e3".to_string()),
        Limit::Text("0x10".to_string()),
        Limit::Text("٣".to_string()),
        Limit::Text("100000".to_string()),
        Limit::Text("99999999999999999999999".to_string()),
        Limit::Text("max".to_string()),
    ] {
        let problem = save(memory_limit_gb(Some(limit.clone()))).await;
        assert_eq!(
            problem.unwrap_err(),
            "A memory limit GB is a whole number of GB, from 1 to 99999. With no value, the \
             limit is 62.5% of the system's memory.",
            "{limit:?}"
        );
    }
    assert_eq!(
        record::Model::get(db).await.unwrap().memory_limit_gb,
        Some(8)
    );

    // With more than one field wrong, the answer is about the first, as the page has them.
    let wrong = Changes {
        username: Some("Dev".to_string()),
        dotfiles_repo: Some("two words".to_string()),
        repos_dir: Some("clones".to_string()),
        fqdn: Some("https://m8r.example.com".to_string()),
        memory_limit_gb: Some(text("8 GB")),
    };
    let first = |wrong: &Changes| {
        let wrong = wrong.clone();
        async move {
            let problem = save(wrong).await.unwrap_err();
            problem.split(' ').take(3).collect::<Vec<_>>().join(" ")
        }
    };
    assert_eq!(first(&wrong).await, "A username is");
    let wrong = Changes {
        username: None,
        ..wrong
    };
    assert_eq!(first(&wrong).await, "A dotfiles repo");
    let wrong = Changes {
        dotfiles_repo: None,
        ..wrong
    };
    assert_eq!(first(&wrong).await, "A repos dir");
    let wrong = Changes {
        repos_dir: None,
        ..wrong
    };
    assert_eq!(first(&wrong).await, "An FQDN is");
    let wrong = Changes {
        fqdn: None,
        ..wrong
    };
    assert_eq!(first(&wrong).await, "A memory limit");

    // A change has only what changes, and one that's wrong saves nothing of it.
    let all = Changes {
        username: Some("gns".to_string()),
        dotfiles_repo: Some("git@git.example.com:gns/dotfiles.git".to_string()),
        repos_dir: Some("~/git".to_string()),
        fqdn: Some("m8r.example.com".to_string()),
        memory_limit_gb: Some(Some(Limit::Number(8))),
    };
    save(all).await.unwrap();
    let one = save(repos_dir("/srv/clones")).await.unwrap();
    assert_eq!(
        (
            one.username.as_str(),
            one.dotfiles_repo.as_str(),
            one.repos_dir.as_str(),
            one.fqdn.as_str(),
            one.memory_limit_gb,
        ),
        (
            "gns",
            "git@git.example.com:gns/dotfiles.git",
            "/srv/clones",
            "m8r.example.com",
            Some(8)
        )
    );
    for wrong in [
        Changes {
            username: Some("dev".to_string()),
            repos_dir: Some("clones".to_string()),
            ..Changes::default()
        },
        Changes {
            username: Some("dev".to_string()),
            ..fqdn("https://other.example.com")
        },
        Changes {
            fqdn: Some("other.example.com".to_string()),
            ..memory_limit_gb(Some(Limit::Number(0)))
        },
    ] {
        assert!(save(wrong).await.is_err());
    }
    let kept = record::Model::get(db).await.unwrap();
    assert_eq!(
        (kept.username.as_str(), kept.repos_dir.as_str()),
        ("gns", "/srv/clones")
    );
    assert_eq!(
        (kept.fqdn.as_str(), kept.memory_limit_gb),
        ("m8r.example.com", Some(8))
    );
    // Nobody sets the key pair: no change has it.
    assert_eq!(
        (kept.ssh_public_key.as_str(), kept.ssh_private_key.as_str()),
        ("", "")
    );
}

#[test]
fn a_path_is_from_the_repos_dir_unless_it_says_its_whole_place() {
    let home = Path::new("/home/m8r");
    // (the repos dir, a repo's path, the directory of its clone)
    for (repos_dir, path, dir) in [
        // From the repos dir, which is in the home or says its own place.
        ("~/git", "rgnets/rxg", "/home/m8r/git/rgnets/rxg"),
        ("~/git", " rgnets/rxg ", "/home/m8r/git/rgnets/rxg"),
        ("~/git/", "project", "/home/m8r/git/project"),
        ("~", "project", "/home/m8r/project"),
        (
            "~/src/clones",
            "group/project",
            "/home/m8r/src/clones/group/project",
        ),
        ("/srv/clones", "group/project", "/srv/clones/group/project"),
        ("/", "srv/project", "/srv/project"),
        // A path that says its whole place is there, whatever the repos dir is.
        ("~/git", "/srv/project", "/srv/project"),
        ("/srv/clones", "/srv/project", "/srv/project"),
        (
            "~/git",
            "~/elsewhere/project",
            "/home/m8r/elsewhere/project",
        ),
        (
            "/srv/clones",
            "~/elsewhere/project",
            "/home/m8r/elsewhere/project",
        ),
        ("~/git", "~", "/home/m8r"),
        ("~/git", "~/git/project", "/home/m8r/git/project"),
        // What follows `~/` is in the home, with one slash more too.
        ("~//git", "group/project", "/home/m8r/git/group/project"),
        ("~//", "group/project", "/home/m8r/group/project"),
        (
            "~/git",
            "~//elsewhere/project",
            "/home/m8r/elsewhere/project",
        ),
        ("~/git", "~///", "/home/m8r"),
        // A `~` that isn't the home's stays a name.
        ("~/git", "~other/x", "/home/m8r/~other/x"),
        ("~/git", "group/~x", "/home/m8r/git/group/~x"),
    ] {
        assert_eq!(
            record::dir_of(repos_dir, path, home),
            Path::new(dir),
            "{path} with {repos_dir}"
        );
    }
}

#[tokio::test]
#[serial]
async fn the_records_home_is_the_one_of_the_account_that_m8r_runs_as() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let own = std::env::home_dir().unwrap();

    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(
        settings.dir_of("group/project"),
        own.join("git/group/project")
    );
    assert_eq!(settings.dir_of("~/elsewhere"), own.join("elsewhere"));
    assert_eq!(settings.dir_of("/srv/project"), Path::new("/srv/project"));

    let moved = record::Model::change(db, None, repos_dir("/srv/clones")).await;
    let moved = moved.unwrap().unwrap().record;
    assert_eq!(
        moved.dir_of("group/project"),
        Path::new("/srv/clones/group/project")
    );
    assert_eq!(moved.dir_of("~/elsewhere"), own.join("elsewhere"));
}

#[tokio::test]
#[serial]
async fn a_start_makes_a_key_once_and_keeps_the_home_in_step() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-key");
    let account = managed(&sandbox, "dev");
    let (dir, private, public) = key_files(&account);
    let start = || async { record::Model::manage(db, &account).await.unwrap() };
    let in_home = || {
        (
            fs::read_to_string(&private).unwrap(),
            fs::read_to_string(&public).unwrap(),
        )
    };

    // The first start: m8r makes an Ed25519 pair, whose comment names m8r and its host.
    let first = start().await.unwrap();
    assert!(
        first.ssh_public_key.starts_with("ssh-ed25519 AAAA"),
        "{}",
        first.ssh_public_key
    );
    assert!(
        first.ssh_public_key.ends_with(" m8r@m8r.example.com"),
        "{}",
        first.ssh_public_key
    );
    assert!(first
        .ssh_private_key
        .starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
    // The record has it, and the home has it with the modes that `ssh` wants.
    let kept = record::Model::get(db).await.unwrap();
    assert!(kept.ssh_private_key == first.ssh_private_key);
    assert_eq!(kept.ssh_public_key, first.ssh_public_key);
    let (held_private, held_public) = in_home();
    assert!(held_private == first.ssh_private_key);
    assert_eq!(held_public, format!("{}\n", first.ssh_public_key));
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));
    // The key has no passphrase: `ssh-keygen` reads it without one.
    let read = ssh_keygen()
        .args(["-y", "-P", "", "-f"])
        .arg(&private)
        .output()
        .unwrap();
    assert!(read.status.success());
    assert_eq!(
        key_of(&String::from_utf8_lossy(&read.stdout)),
        key_of(&first.ssh_public_key)
    );

    // A second start keeps the key, and writes no file that says the same.
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for file in [&private, &public] {
        let held = fs::File::options().write(true).open(file).unwrap();
        held.set_modified(long_ago).unwrap();
    }
    let second = start().await.unwrap();
    assert!(second.ssh_private_key == first.ssh_private_key);
    assert_eq!(second.ssh_public_key, first.ssh_public_key);
    for file in [&private, &public] {
        assert_eq!(fs::metadata(file).unwrap().modified().unwrap(), long_ago);
    }

    // A new home gets the same key back: the record is the identity that outlives a home.
    fs::remove_dir_all(&account.home).unwrap();
    let third = start().await.unwrap();
    assert!(third.ssh_private_key == first.ssh_private_key);
    assert!(in_home() == (held_private.clone(), held_public.clone()));
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));

    // Modes that went wrong are put right.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&public, fs::Permissions::from_mode(0o600)).unwrap();
    start().await.unwrap();
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));

    // And a home that has another key gets the record's. A file that's too open gives its
    // modes to nothing: the key is in a new file.
    make_key_over(&account);
    assert!(in_home() != (held_private.clone(), held_public.clone()));
    fs::set_permissions(&private, fs::Permissions::from_mode(0o666)).unwrap();
    let last = start().await.unwrap();
    assert!(last.ssh_private_key == first.ssh_private_key);
    assert!(in_home() == (held_private, held_public));
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));
}

/// Another key pair in the place of the one that the account's home has.
fn make_key_over(account: &Managed) {
    let (_, private, public) = key_files(account);
    fs::remove_file(private).unwrap();
    fs::remove_file(public).unwrap();
    make_key(account, "another@host.example.com");
}

#[tokio::test]
#[serial]
async fn a_key_that_the_home_has_is_taken() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-key-taken");
    let account = managed(&sandbox, "dev");
    let (dir, private, public) = key_files(&account);

    // The home has a key already, which the forges know.
    make_key(&account, "from-before@old.example.com");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let held_private = fs::read_to_string(&private).unwrap();
    let held_public = fs::read_to_string(&public).unwrap();

    let taken = record::Model::manage(db, &account).await.unwrap().unwrap();
    assert!(taken.ssh_private_key == held_private);
    assert_eq!(format!("{}\n", taken.ssh_public_key), held_public);
    assert!(
        taken
            .ssh_public_key
            .ends_with(" from-before@old.example.com"),
        "{}",
        taken.ssh_public_key
    );
    // The home keeps it, and m8r makes no other.
    assert!(fs::read_to_string(&private).unwrap() == held_private);
    assert_eq!(fs::read_to_string(&public).unwrap(), held_public);
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));

    // A private key alone says its other half.
    record::Model::reset(db).await.unwrap();
    fs::remove_file(&public).unwrap();
    let derived = record::Model::manage(db, &account).await.unwrap().unwrap();
    assert!(derived.ssh_private_key == held_private);
    assert_eq!(key_of(&derived.ssh_public_key), key_of(&held_public));
    assert_eq!(
        fs::read_to_string(&public).unwrap(),
        format!("{}\n", derived.ssh_public_key)
    );
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));
}

#[tokio::test]
#[serial]
async fn the_public_key_is_what_the_private_key_says() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-key-other-half");
    let account = managed(&sandbox, "dev");
    let (_, private, public) = key_files(&account);
    make_key(&account, "dev@laptop.example.com");
    let held_private = fs::read_to_string(&private).unwrap();
    let held_public = fs::read_to_string(&public).unwrap();
    // A private key that others can read is still the account's key.
    fs::set_permissions(&private, fs::Permissions::from_mode(0o644)).unwrap();

    // What the file beside the key holds is shown to nobody: not a copy of the private key,
    // not another pair's public key, and not a line of words. The pages show the record's
    // public key, so it's the one that `ssh-keygen` reads from the private key.
    let other = Sandbox::new("settings-key-another-pair");
    let another = managed(&other, "dev");
    make_key(&another, "another@host.example.com");
    let anothers = fs::read_to_string(key_files(&another).2).unwrap();
    for beside in [held_private.as_str(), anothers.as_str(), "not a key\n"] {
        record::Model::reset(db).await.unwrap();
        fs::write(&public, beside).unwrap();
        let taken = record::Model::manage(db, &account).await.unwrap().unwrap();
        assert!(taken.ssh_private_key == held_private);
        assert!(
            !has_private_key(&taken.ssh_public_key, &held_private),
            "the public key has the private key in it"
        );
        assert_eq!(format!("{}\n", taken.ssh_public_key), held_public);
        // The home has the pair now, with the modes that `ssh` wants.
        assert_eq!(fs::read_to_string(&public).unwrap(), held_public);
        assert!(fs::read_to_string(&private).unwrap() == held_private);
        assert_eq!(modes(&account), (0o700, 0o600, 0o644));
    }
}

#[tokio::test]
#[serial]
async fn what_m8r_cant_do_for_the_key_is_a_problem_with_no_key_in_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-key-problems");
    let account = managed(&sandbox, "dev");
    let (dir, private, public) = key_files(&account);
    let start = || async { record::Model::manage(db, &account).await.unwrap() };

    // Something is in the way of the directory. The record has the account's name anyway.
    fs::create_dir_all(&account.home).unwrap();
    fs::write(&dir, "in the way").unwrap();
    let problem = start().await.unwrap_err();
    let cant_write = format!("m8r can't write its SSH key in {}: ", dir.display());
    assert!(problem.starts_with(&cant_write), "{problem}");
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(
        (settings.username.as_str(), settings.ssh_public_key.as_str()),
        ("dev", "")
    );
    fs::remove_file(&dir).unwrap();

    // A key that's blank, and one that `ssh-keygen` can't read to say its other half: m8r
    // takes neither, makes no key over it, and says what to do.
    fs::create_dir_all(&dir).unwrap();
    fs::write(&private, "\n").unwrap();
    fs::write(&public, "\n").unwrap();
    let problem = start().await.unwrap_err();
    assert_eq!(
        problem,
        format!(
            "The SSH key in {} is blank. Remove its files, and m8r makes a new key at its next \
             start.",
            dir.display()
        )
    );
    fs::remove_file(&public).unwrap();
    fs::write(&private, "no key at all: d2hhdGV2ZXI\n").unwrap();
    let problem = start().await.unwrap_err();
    let no_other_half = format!(
        "ssh-keygen can't read {} to say its public key. It said: ",
        private.display()
    );
    assert!(problem.starts_with(&no_other_half), "{problem}");
    assert!(
        problem.ends_with(
            " m8r can't use a key that has a passphrase. Remove the key's files, and m8r makes \
             a new key at its next start."
        ),
        "{problem}"
    );
    assert!(!problem.contains("d2hhdGV2ZXI"), "{problem}");
    // A `.pub` beside such a key makes it no key: m8r shows nothing that it can't check.
    fs::write(&public, "ssh-ed25519 AAAAnotchecked someone@host\n").unwrap();
    let problem = start().await.unwrap_err();
    assert!(problem.starts_with(&no_other_half), "{problem}");
    assert!(record::Model::get(db)
        .await
        .unwrap()
        .ssh_public_key
        .is_empty());
    fs::remove_file(&public).unwrap();
    assert_eq!(
        fs::read_to_string(&private).unwrap(),
        "no key at all: d2hhdGV2ZXI\n"
    );
    assert!(record::Model::get(db)
        .await
        .unwrap()
        .ssh_private_key
        .is_empty());

    // With the files gone, the next start makes the key.
    fs::remove_file(&private).unwrap();
    let made = start().await.unwrap();
    assert_eq!(modes(&account), (0o700, 0o600, 0o644));

    // The home can't take the key later: the problem says where, and nothing of the key.
    fs::remove_file(&private).unwrap();
    fs::create_dir(&private).unwrap();
    let problem = start().await.unwrap_err();
    assert!(problem.starts_with(&cant_write), "{problem}");
    assert!(
        !has_private_key(&problem, &made.ssh_private_key),
        "the problem has the private key in it"
    );
    // The record keeps the key through it.
    assert!(record::Model::get(db).await.unwrap().ssh_private_key == made.ssh_private_key);
}

#[tokio::test]
#[serial]
async fn the_account_gets_the_username_at_the_next_start() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-username");
    let account = managed(&sandbox, "dev");
    let file = account.username_file();
    assert_eq!(file, sandbox.path("data/username"));
    let said = || fs::read_to_string(&file).unwrap();
    let save = |changes: Changes| async {
        let saved = record::Model::change(db, Some(&account), changes).await;
        saved.unwrap().map(|saved| saved.record)
    };

    // A start: the record takes the name that the account has, and the file says it, on one
    // line.
    let started = record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(started.username, "dev");
    assert_eq!(said(), "dev\n");

    // A new name is for the next start: the record and the file have it, and the account
    // has the name that it had.
    let saved = save(username("next-name")).await.unwrap();
    assert_eq!(saved.username, "next-name");
    assert_eq!(said(), "next-name\n");
    assert_eq!(account.username, "dev");
    // Blank is the name that the account has.
    assert_eq!(save(username(" ")).await.unwrap().username, "dev");
    assert_eq!(said(), "dev\n");

    // The entrypoint can't give the account a name that another account has, or one that's
    // no account's name. Nothing is saved then.
    save(username("next-name")).await.unwrap();
    assert_eq!(
        save(username("root")).await.unwrap_err(),
        "This system already has an account \"root\", so m8r's account can't take that name."
    );
    assert!(save(username("Next Name")).await.is_err());
    let both = Changes {
        username: Some("root".to_string()),
        repos_dir: Some("/srv/clones".to_string()),
        ..Changes::default()
    };
    assert!(save(both).await.is_err());
    let kept = record::Model::get(db).await.unwrap();
    assert_eq!(
        (kept.username.as_str(), kept.repos_dir.as_str()),
        ("next-name", "~/git")
    );
    assert_eq!(said(), "next-name\n");

    // A change of another field keeps the name.
    let saved = save(repos_dir("/srv/clones")).await.unwrap();
    assert_eq!(saved.username, "next-name");
    assert_eq!(said(), "next-name\n");

    // The next start: the entrypoint gave the account the name, and nothing changes.
    let renamed = managed(&sandbox, "next-name");
    let started = record::Model::manage(db, &renamed).await.unwrap().unwrap();
    assert_eq!(started.username, "next-name");
    assert_eq!(said(), "next-name\n");
    // The name that the account has is one that it can keep.
    let saved = record::Model::change(db, Some(&renamed), username("next-name")).await;
    assert_eq!(saved.unwrap().unwrap().record.username, "next-name");

    // A start where the account doesn't have the record's name: the name stays, as the
    // developer saved it, and the file says it for the next start. It does where the file is
    // lost, and where it was written by hand and the entrypoint went by it.
    let saved = record::Model::change(db, Some(&renamed), username("later-name")).await;
    assert_eq!(saved.unwrap().unwrap().record.username, "later-name");
    fs::remove_file(&file).unwrap();
    let started = record::Model::manage(db, &renamed).await.unwrap().unwrap();
    assert_eq!(started.username, "later-name");
    assert_eq!(said(), "later-name\n");
    fs::write(&file, "other\n").unwrap();
    let by_hand = managed(&sandbox, "other");
    let started = record::Model::manage(db, &by_hand).await.unwrap().unwrap();
    assert_eq!(started.username, "later-name");
    assert_eq!(said(), "later-name\n");

    // A name that another account has is one that the account can never take. A record from
    // a place where a name was only a name can have one: it takes the account's name then,
    // as a blank one does.
    for name in ["root", ""] {
        let only_a_name = record::Model::change(db, None, username(name)).await;
        assert_eq!(only_a_name.unwrap().unwrap().record.username, name);
        let started = record::Model::manage(db, &by_hand).await.unwrap().unwrap();
        assert_eq!(started.username, "other", "{name}");
        assert_eq!(said(), "other\n", "{name}");
    }
}

#[tokio::test]
#[serial]
async fn the_files_say_what_a_start_applies() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-files");
    let account = managed(&sandbox, "dev");
    let save = |changes: Changes| async {
        let saved = record::Model::change(db, Some(&account), changes).await;
        saved.unwrap().unwrap()
    };

    // A start: a record with no FQDN and no memory limit has no file for them.
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "", ""));

    // A save writes the file of what it changes: one line, which is the value as it's kept.
    save(fqdn(" M8R.Example.com ")).await;
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", ""));
    save(memory_limit_gb(text("016"))).await;
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));
    save(memory_limit_gb(Some(Limit::Number(99_999)))).await;
    assert_eq!(
        files_say(&account),
        lines("dev", "m8r.example.com", "99999")
    );
    // Each file is put in its place whole, and nothing else is left in the directory.
    let mut names: Vec<String> = fs::read_dir(&account.data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["fqdn", "memory_limit_gb", "username"]);
    // A change of another field keeps them.
    save(repos_dir("/srv/clones")).await;
    assert_eq!(
        files_say(&account),
        lines("dev", "m8r.example.com", "99999")
    );

    // With no value, the file goes: what starts m8r then takes its own value.
    save(fqdn("")).await;
    assert_eq!(files_say(&account), lines("dev", "", "99999"));
    save(memory_limit_gb(None)).await;
    assert_eq!(files_say(&account), lines("dev", "", ""));
    save(memory_limit_gb(Some(Limit::Number(8)))).await;
    save(memory_limit_gb(text(""))).await;
    assert_eq!(files_say(&account), lines("dev", "", ""));
    // To take away what isn't there is no failure.
    save(fqdn("")).await;
    save(memory_limit_gb(None)).await;

    // A start makes the files say the record again, whatever they said: files that are
    // lost, files that were written by hand, and a file where the record has no value.
    let both = Changes {
        fqdn: Some("m8r.example.com".to_string()),
        ..memory_limit_gb(Some(Limit::Number(16)))
    };
    save(both).await;
    for name in ["fqdn", "memory_limit_gb"] {
        fs::remove_file(account.data.join(name)).unwrap();
    }
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));
    fs::write(account.data.join("fqdn"), "other.example.com\n").unwrap();
    fs::write(account.data.join("memory_limit_gb"), "64\n").unwrap();
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));
    record::Model::change(db, None, fqdn(""))
        .await
        .unwrap()
        .unwrap();
    let cleared = record::Model::change(db, None, memory_limit_gb(None)).await;
    cleared.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "", ""));

    // What reads a file takes no link. So a link that leads to the right line isn't the
    // file: a file takes its place, and what the link led to stays as it was.
    save(memory_limit_gb(Some(Limit::Number(16)))).await;
    let (file, elsewhere) = (account.data.join("memory_limit_gb"), sandbox.path("limit"));
    fs::write(&elsewhere, "16\n").unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert!(fs::symlink_metadata(&file).unwrap().is_file());
    assert_eq!(files_say(&account), lines("dev", "", "16"));
    std::os::unix::fs::symlink(&elsewhere, account.data.join("fqdn")).unwrap();
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "", "16"));
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "16\n");

    // The same for what's left where m8r makes the new file: the line goes in a file of
    // its own, and never where a link there leads.
    let left = account.data.join("fqdn.new");
    std::os::unix::fs::symlink(&elsewhere, &left).unwrap();
    save(fqdn("m8r.example.com")).await;
    assert!(fs::symlink_metadata(account.data.join("fqdn"))
        .unwrap()
        .is_file());
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "16\n");
    assert!(fs::symlink_metadata(&left).is_err());
    fs::write(&left, "other.example.com\n").unwrap();
    save(fqdn("")).await;
    save(fqdn("m8r.example.com")).await;
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "16"));

    // A start that can't write a file says which one, and the others say the record.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let problem = record::Model::manage(db, &account).await.unwrap();
    let problem = problem.unwrap_err();
    assert!(
        problem.starts_with(&format!("m8r can't write {}: ", file.display())),
        "{problem}"
    );
    assert_eq!(
        file_says(&account, "fqdn"),
        lines("", "m8r.example.com", "")[1]
    );
}

#[tokio::test]
#[serial]
async fn the_record_takes_the_name_that_people_reach_m8r_at_once() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-fqdn");
    let start = |url: &'static str| async {
        let account = reached_at(&sandbox, "dev", url);
        let started = record::Model::manage(db, &account).await.unwrap().unwrap();
        (started.fqdn, file_says(&account, "fqdn"))
    };

    // An address that isn't `https` and a name with a dot gives the record nothing: a name
    // that's only for this machine, an address in numbers, and a name with no `https`.
    for url in [
        "http://m8r.example.com",
        "http://localhost:5150",
        "https://localhost",
        "https://m8r",
        "https://192.168.1.10",
        "https://[2001:db8::1]",
        "ftp://m8r.example.com",
        "m8r.example.com",
        "",
        "https://127.0.0.0x1",
        // With a port, a path or a user, the name isn't all of the address: `https://` and
        // the name would be another place.
        "https://m8r.example.com:8443",
        "https://m8r.example.com/m8r",
        "https://m8r.example.com/?next=1",
        "https://m8r.example.com/#top",
        "https://dev@m8r.example.com",
        "https://dev:word@m8r.example.com",
    ] {
        assert_eq!(start(url).await, (String::new(), None), "{url}");
    }

    // `https` and a name: the record takes the name, lowercase, and the file says it. The
    // address can say it in more than one way.
    let name = "m8r.example.com".to_string();
    let line = Some("m8r.example.com\n".to_string());
    for url in [
        "https://m8r.example.com",
        "https://M8R.Example.com/",
        "HTTPS://m8r.example.com:443",
        " https://m8r.example.com\n",
    ] {
        record::Model::reset(db).await.unwrap();
        assert_eq!(start(url).await, (name.clone(), line.clone()), "{url}");
    }
    // That was once. From then on the record rules, whatever the environment says.
    for url in [
        "https://other.example.com",
        "http://localhost:5150",
        "https://m8r.example.com",
    ] {
        assert_eq!(start(url).await, (name.clone(), line.clone()), "{url}");
    }
    // A name that the developer saved stays too.
    let saved = record::Model::change(db, None, fqdn("mine.example.com")).await;
    saved.unwrap().unwrap();
    let mine = ("mine.example.com", "mine.example.com\n");
    assert_eq!(
        start("https://other.example.com").await,
        (mine.0.to_string(), Some(mine.1.to_string()))
    );
    // A record that the developer made blank again takes the name at the next start: with
    // no name, the address is the environment's, and that's what it says.
    record::Model::change(db, None, fqdn(""))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        start("https://other.example.com").await.0,
        "other.example.com"
    );

    // Where m8r manages no account, a start gives the record no name.
    record::Model::reset(db).await.unwrap();
    record::start(&boot.app_context).await.unwrap();
    assert_eq!(record::Model::get(db).await.unwrap().fqdn, "");
}

#[test]
fn the_memory_limit_in_force_is_what_the_cgroup_says() {
    let sandbox = Sandbox::new("settings-memory-max");
    let file = sandbox.path("memory.max");
    // No such file: m8r isn't in a cgroup that it can read.
    assert_eq!(record::memory_max(&file), None);
    for (says, bytes) in [
        ("10737418240\n", Some(10_737_418_240)),
        ("42949672960", Some(42_949_672_960)),
        // A cgroup with no limit of its own.
        ("max\n", None),
        ("", None),
        ("-1\n", None),
        ("10G\n", None),
    ] {
        fs::write(&file, says).unwrap();
        assert_eq!(record::memory_max(&file), bytes, "{says:?}");
    }
}

#[test]
fn a_limit_in_force_of_whole_gb_is_a_set_one() {
    const GB: u64 = 1024 * 1024 * 1024;
    for (bytes, set) in [
        (GB, true),
        (10 * GB, true),
        (99_999 * GB, true),
        // 62.5% of a system that has a little less than 16 GB, as the host counts it.
        (10_430_919_680, false),
        (10 * GB - 4096, false),
        (10 * GB + GB / 2, false),
    ] {
        assert_eq!(record::memory_is_set(bytes), set, "{bytes}");
    }
}

#[test]
fn a_change_says_no_memory_limit_with_null_and_keeps_it_with_no_field() {
    let read = |json: &str| serde_json::from_str::<Changes>(json).unwrap();
    // No field: the limit stays.
    assert_eq!(read("{}").memory_limit_gb, None);
    assert_eq!(read(r#"{"fqdn": "m8r.example.com"}"#).memory_limit_gb, None);
    // `null` takes it away.
    assert_eq!(
        read(r#"{"memory_limit_gb": null}"#).memory_limit_gb,
        Some(None)
    );
    // A number, the same in text, and a number that the check refuses in its own words.
    for (json, limit) in [
        ("8", Limit::Number(8)),
        ("0", Limit::Number(0)),
        ("-8", Limit::Number(-8)),
        ("1.5", Limit::Fraction(1.5)),
        ("8.0", Limit::Fraction(8.0)),
        ("1e30", Limit::Fraction(1e30)),
        (r#""8""#, Limit::Text("8".to_string())),
        (r#""""#, Limit::Text(String::new())),
    ] {
        let changes = read(&format!(r#"{{"memory_limit_gb": {json}}}"#));
        assert_eq!(changes.memory_limit_gb, Some(Some(limit)), "{json}");
    }
    // The page's field shows what was typed, as it was typed.
    assert_eq!(Limit::Text(" 8 GB".to_string()).text(), " 8 GB");
    assert_eq!(Limit::Number(8).text(), "8");
    // What isn't a number or text is no change at all.
    for json in ["true", "[8]", r#"{"gb": 8}"#] {
        let changes = format!(r#"{{"memory_limit_gb": {json}}}"#);
        assert!(serde_json::from_str::<Changes>(&changes).is_err(), "{json}");
    }
}

#[tokio::test]
#[serial]
async fn a_save_says_whether_it_changed_what_a_start_applies() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-needs-restart");
    let account = managed(&sandbox, "dev");
    let needs_restart = |managed: Option<&Managed>, changes: Changes| {
        let managed = managed.cloned();
        async move {
            let saved = record::Model::change(db, managed.as_ref(), changes).await;
            saved.unwrap().unwrap().needs_restart
        }
    };

    // A start applies the username, the FQDN and the memory limit GB. A change of one of
    // them needs a restart, and to save what the record has changes nothing.
    for (change, again) in [
        (username("next-name"), username(" next-name ")),
        (fqdn("m8r.example.com"), fqdn("M8R.Example.com")),
        (memory_limit_gb(text("8")), memory_limit_gb(text("08"))),
        (
            memory_limit_gb(Some(Limit::Number(16))),
            memory_limit_gb(text("16")),
        ),
        (memory_limit_gb(None), memory_limit_gb(text(""))),
        (fqdn(""), fqdn(" ")),
    ] {
        assert!(needs_restart(None, change.clone()).await, "{change:?}");
        assert!(!needs_restart(None, again.clone()).await, "{again:?}");
        assert!(!needs_restart(None, change.clone()).await, "{change:?}");
    }
    // The page sends each field with a save. One of the three among them is enough.
    let all = |fqdn: &str| Changes {
        username: Some("next-name".to_string()),
        dotfiles_repo: Some("git@git.example.com:dev/dotfiles.git".to_string()),
        repos_dir: Some("/srv/clones".to_string()),
        fqdn: Some(fqdn.to_string()),
        memory_limit_gb: Some(text("")),
    };
    assert!(!needs_restart(None, all("")).await);
    assert!(needs_restart(None, all("m8r.example.com")).await);
    // No start applies another field.
    let others = Changes {
        dotfiles_repo: Some(String::new()),
        ..repos_dir("~/git")
    };
    assert!(!needs_restart(None, others).await);
    assert!(!needs_restart(None, Changes::default()).await);
    // A change that's refused isn't saved, so it has nothing to say.
    let refused = record::Model::change(db, None, fqdn("https://m8r.example.com")).await;
    assert!(refused.unwrap().is_err());

    // Where m8r manages its account, a blank username is the name that the account has.
    // That's a change only if the record has another name.
    assert!(needs_restart(Some(&account), username("")).await);
    assert!(!needs_restart(Some(&account), username("dev")).await);
    assert!(!needs_restart(Some(&account), username(" ")).await);
}

#[tokio::test]
#[serial]
async fn a_save_that_fails_leaves_the_record_and_the_files_as_they_were() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-save-fails");
    let account = managed(&sandbox, "dev");
    let file = account.username_file();
    let kept = || async {
        let settings = record::Model::get(db).await.unwrap();
        (
            settings.username,
            settings.repos_dir,
            settings.fqdn,
            settings.memory_limit_gb,
        )
    };
    let all = || Changes {
        username: Some("next-name".to_string()),
        repos_dir: Some("/srv/clones".to_string()),
        fqdn: Some("next.example.com".to_string()),
        memory_limit_gb: Some(Some(Limit::Number(16))),
        dotfiles_repo: None,
    };
    let as_new = ("dev".to_string(), "~/git".to_string(), String::new(), None);
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "", ""));

    // The database refuses the change: the files keep what they said, so no start renames
    // the account, moves m8r to another name or gives it another limit. A file that wasn't
    // there is gone again.
    let refuse = "CREATE TRIGGER settings_refused BEFORE UPDATE ON settings
         BEGIN SELECT RAISE(ABORT, 'refused'); END";
    db.execute_unprepared(refuse).await.unwrap();
    let failed = record::Model::change(db, Some(&account), all()).await;
    assert!(failed.is_err());
    assert_eq!(kept().await, as_new);
    assert_eq!(files_say(&account), lines("dev", "", ""));
    db.execute_unprepared("DROP TRIGGER settings_refused")
        .await
        .unwrap();

    // The database takes the change and then refuses to keep it: the commit fails, after
    // the files were written. They say again what they said, and the new one is gone.
    let dangle = "CREATE TABLE kept (id integer PRIMARY KEY);
         CREATE TABLE dangling (kept_id integer REFERENCES kept (id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER settings_dangle AFTER UPDATE ON settings
         BEGIN INSERT INTO dangling (kept_id) VALUES (1); END";
    let settle = "DROP TRIGGER settings_dangle; DROP TABLE dangling; DROP TABLE kept";
    db.execute_unprepared(dangle).await.unwrap();
    let failed = record::Model::change(db, Some(&account), all()).await;
    let problem = failed.unwrap_err().to_string();
    assert!(
        problem.contains("FOREIGN KEY constraint failed"),
        "{problem}"
    );
    assert_eq!(kept().await, as_new);
    assert_eq!(files_say(&account), lines("dev", "", ""));
    db.execute_unprepared(settle).await.unwrap();

    // The same with a record that has each value: the files say those again.
    let had = Changes {
        fqdn: Some("m8r.example.com".to_string()),
        ..memory_limit_gb(Some(Limit::Number(8)))
    };
    let saved = record::Model::change(db, Some(&account), had).await;
    saved.unwrap().unwrap();
    let had = (
        "dev".to_string(),
        "~/git".to_string(),
        "m8r.example.com".to_string(),
        Some(8),
    );
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "8"));
    // A change that fails before the commit, and one that fails at it: a file with another
    // value, and a file that went.
    for refusal in [(refuse, "DROP TRIGGER settings_refused"), (dangle, settle)] {
        db.execute_unprepared(refusal.0).await.unwrap();
        for changes in [all(), fqdn(""), memory_limit_gb(None)] {
            let failed = record::Model::change(db, Some(&account), changes).await;
            assert!(failed.is_err());
            assert_eq!(kept().await, had);
            assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "8"));
        }
        db.execute_unprepared(refusal.1).await.unwrap();
    }

    // A file can't be written: the record keeps all that it had, the save says which file,
    // and the other files say the record.
    for name in ["username", "fqdn", "memory_limit_gb"] {
        let file = account.data.join(name);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let failed = record::Model::change(db, Some(&account), all()).await;
        let problem = failed.unwrap_err().to_string();
        assert!(
            problem.starts_with(&format!("m8r can't write {}: ", file.display())),
            "{problem}"
        );
        // That file says what it said, so nothing is to put back in it.
        assert!(!problem.contains("didn't get back"), "{problem}");
        assert_eq!(kept().await, had, "{name}");
        let mut says = lines("dev", "m8r.example.com", "8");
        for (said, other) in files_say(&account).iter().zip(&mut says) {
            // The file that's a directory says nothing.
            if said.is_none() {
                *other = None;
            }
        }
        assert_eq!(files_say(&account), says, "{name}");
        assert_eq!(says.iter().flatten().count(), 2, "{name}");
        fs::remove_dir(&file).unwrap();
        record::Model::manage(db, &account).await.unwrap().unwrap();
        assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "8"));
    }

    // The commit fails, and then a file can't be put back: the error says which one, and
    // that what starts m8r reads it. Here a directory is where m8r makes a file's new line.
    // To take a file away needs no new line, and to put it back does.
    db.execute_unprepared(dangle).await.unwrap();
    let in_the_way = account.data.join("fqdn.new");
    fs::create_dir(&in_the_way).unwrap();
    // The directory is in no other file's way: a change of the limit is put back whole.
    let failed = record::Model::change(db, Some(&account), memory_limit_gb(text("32"))).await;
    let problem = failed.unwrap_err().to_string();
    assert!(!problem.contains("didn't get back"), "{problem}");
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "8"));
    let failed = record::Model::change(db, Some(&account), fqdn("")).await;
    let problem = failed.unwrap_err().to_string();
    let cant_write = format!("m8r can't write {}: ", account.data.join("fqdn").display());
    for said in [
        "FOREIGN KEY constraint failed",
        "The file didn't get back what it said, and what starts m8r reads it: ",
        &cant_write,
    ] {
        assert!(problem.contains(said), "{said}: {problem}");
    }
    // The record has the name still, and the file is gone.
    assert_eq!(kept().await, had);
    assert_eq!(files_say(&account), lines("dev", "", "8"));
    // The next start of the pages puts it right.
    db.execute_unprepared(settle).await.unwrap();
    fs::remove_dir(&in_the_way).unwrap();
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "m8r.example.com", "8"));

    // A change needs only the files of what it has.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let saved = record::Model::change(db, Some(&account), repos_dir("~/src")).await;
    assert_eq!(saved.unwrap().unwrap().record.repos_dir, "~/src");
    let saved = record::Model::change(db, Some(&account), fqdn("other.example.com")).await;
    assert_eq!(saved.unwrap().unwrap().record.fqdn, "other.example.com");
    assert_eq!(
        file_says(&account, "fqdn"),
        Some("other.example.com\n".to_string())
    );

    // With the file's place free again, the record and the files have all of it.
    fs::remove_dir(&file).unwrap();
    let saved = record::Model::change(db, Some(&account), all()).await;
    assert_eq!(saved.unwrap().unwrap().record.username, "next-name");
    assert_eq!(
        kept().await,
        (
            "next-name".to_string(),
            "/srv/clones".to_string(),
            "next.example.com".to_string(),
            Some(16)
        )
    );
    assert_eq!(
        files_say(&account),
        lines("next-name", "next.example.com", "16")
    );
}

#[tokio::test]
#[serial]
async fn changes_that_come_together_keep_each_other() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let source = "git@git.example.com:dev/dotfiles.git";

    // Each one writes only what it has, so neither puts back what the other changed.
    for _ in 0..5 {
        record::Model::reset(db).await.unwrap();
        let (one, other, third) = tokio::join!(
            record::Model::change(db, None, dotfiles_repo(source)),
            record::Model::change(db, None, repos_dir("/srv/clones")),
            record::Model::change(db, None, username("dev")),
        );
        for saved in [one, other, third] {
            saved.unwrap().unwrap();
        }
        let kept = record::Model::get(db).await.unwrap();
        assert_eq!(
            (
                kept.username.as_str(),
                kept.dotfiles_repo.as_str(),
                kept.repos_dir.as_str()
            ),
            ("dev", source, "/srv/clones")
        );
    }
}

#[tokio::test]
#[serial]
async fn a_failed_save_does_not_undo_the_files_of_a_save_that_came_with_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-two-saves");
    let account = managed(&sandbox, "dev");
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(files_say(&account), lines("dev", "", ""));

    // A save that names a username can't be committed. Another save can.
    db.execute_unprepared(
        "CREATE TABLE kept (id integer PRIMARY KEY);
         CREATE TABLE dangling
           (kept_id integer REFERENCES kept (id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER settings_dangle AFTER UPDATE OF username ON settings
         BEGIN INSERT INTO dangling (kept_id) VALUES (1); END",
    )
    .await
    .unwrap();
    // The first save asks `id` whether its name is free, so the second one comes while it
    // waits. Its commit then fails, and it puts the files back.
    let fails = Changes {
        username: Some("next-name".to_string()),
        fqdn: Some("fails.example.com".to_string()),
        ..Changes::default()
    };
    let (failed, worked) = tokio::join!(
        record::Model::change(db, Some(&account), fails),
        record::Model::change(db, Some(&account), fqdn("works.example.com")),
    );
    db.execute_unprepared("DROP TRIGGER settings_dangle; DROP TABLE dangling; DROP TABLE kept")
        .await
        .unwrap();
    assert!(failed.is_err(), "the first save's commit fails");
    worked.unwrap().unwrap();

    // The files say what the record says: the save that failed took nothing of the other.
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(
        (settings.username.as_str(), settings.fqdn.as_str()),
        ("dev", "works.example.com")
    );
    assert_eq!(files_say(&account), lines("dev", "works.example.com", ""));
}

#[tokio::test]
#[serial]
async fn where_m8r_manages_no_account_it_only_keeps_the_record() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let db = &ctx.db;
    let sandbox = Sandbox::new("settings-not-managed");
    let account = managed(&sandbox, "dev");
    // The tests' config says that m8r manages nothing.
    assert_eq!(Managed::of(ctx).await.unwrap(), None);

    // A change keeps what it's given: blank stays blank, a name is only a name, and no file
    // says it.
    let saved = record::Model::change(db, None, username("")).await;
    assert_eq!(saved.unwrap().unwrap().record.username, "");
    let saved = record::Model::change(db, None, username("root")).await;
    assert_eq!(saved.unwrap().unwrap().record.username, "root");
    assert!(!account.data.exists() && !account.home.exists());

    // A start of the pages does nothing for the account, and an error from a start that
    // managed one is over.
    errors::Model::raise(db, errors::ACCOUNT, "m8r can't write its SSH key.", None)
        .await
        .unwrap();
    record::start(ctx).await.unwrap();
    assert!(errors::Model::open(db).await.unwrap().is_empty());
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(
        (settings.username.as_str(), settings.ssh_public_key.as_str()),
        ("root", "")
    );
}
