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
        settings::{self as record, Changes, Managed},
    },
};
use serial_test::serial;

use crate::support::Sandbox;

/// An account for m8r to manage: its home and m8r's data directory are in the sandbox, and
/// neither is there yet.
fn managed(sandbox: &Sandbox, username: &str) -> Managed {
    Managed {
        username: username.to_string(),
        home: sandbox.path("home"),
        data: sandbox.path("data"),
        host: "m8r.example.com".to_string(),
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
        ),
        (1, "", "", "~/git", "", "")
    );

    // The table takes no other row, and the row takes no other id.
    let mut second = record::ActiveModel::new();
    second.id = Set(2);
    assert!(second.insert(db).await.is_err());
    for sql in [
        "INSERT INTO settings (username) VALUES ('other')",
        "INSERT INTO settings (id) VALUES (0)",
        "UPDATE settings SET id = 2",
    ] {
        assert!(db.execute_unprepared(sql).await.is_err(), "{sql}");
    }
    assert_eq!(record::Entity::find().count(db).await.unwrap(), 1);

    // A database that's emptied has the record as a new one does.
    let changed = record::Model::change(db, None, repos_dir("/srv/clones")).await;
    assert_eq!(changed.unwrap().unwrap().repos_dir, "/srv/clones");
    let again = record::Model::reset(db).await.unwrap();
    assert_eq!((again.id, again.repos_dir.as_str()), (1, "~/git"));
    assert_eq!(record::Entity::find().count(db).await.unwrap(), 1);
}

#[tokio::test]
#[serial]
async fn each_field_has_its_check() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let save = |changes: Changes| async move {
        let saved = record::Model::change(db, None, changes).await;
        saved.unwrap()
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

    // A change has only what changes, and one that's wrong saves nothing of it.
    let all = Changes {
        username: Some("gns".to_string()),
        dotfiles_repo: Some("git@git.example.com:gns/dotfiles.git".to_string()),
        repos_dir: Some("~/git".to_string()),
    };
    save(all).await.unwrap();
    let one = save(repos_dir("/srv/clones")).await.unwrap();
    assert_eq!(
        (
            one.username.as_str(),
            one.dotfiles_repo.as_str(),
            one.repos_dir.as_str()
        ),
        ("gns", "git@git.example.com:gns/dotfiles.git", "/srv/clones")
    );
    let wrong = Changes {
        username: Some("dev".to_string()),
        dotfiles_repo: None,
        repos_dir: Some("clones".to_string()),
    };
    assert!(save(wrong).await.is_err());
    let kept = record::Model::get(db).await.unwrap();
    assert_eq!(
        (kept.username.as_str(), kept.repos_dir.as_str()),
        ("gns", "/srv/clones")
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
    let moved = moved.unwrap().unwrap();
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
        saved.unwrap()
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
        dotfiles_repo: None,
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
    assert_eq!(saved.unwrap().unwrap().username, "next-name");

    // A start where the account doesn't have the record's name: the name stays, as the
    // developer saved it, and the file says it for the next start. It does where the file is
    // lost, and where it was written by hand and the entrypoint went by it.
    let saved = record::Model::change(db, Some(&renamed), username("later-name")).await;
    assert_eq!(saved.unwrap().unwrap().username, "later-name");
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
        assert_eq!(only_a_name.unwrap().unwrap().username, name);
        let started = record::Model::manage(db, &by_hand).await.unwrap().unwrap();
        assert_eq!(started.username, "other", "{name}");
        assert_eq!(said(), "other\n", "{name}");
    }
}

#[tokio::test]
#[serial]
async fn a_save_that_fails_leaves_the_record_and_the_file_as_they_were() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("settings-save-fails");
    let account = managed(&sandbox, "dev");
    let file = account.username_file();
    let said = || fs::read_to_string(&file).unwrap();
    let kept = || async {
        let settings = record::Model::get(db).await.unwrap();
        (settings.username, settings.repos_dir)
    };
    let both = || Changes {
        username: Some("next-name".to_string()),
        repos_dir: Some("/srv/clones".to_string()),
        dotfiles_repo: None,
    };
    record::Model::manage(db, &account).await.unwrap().unwrap();
    assert_eq!(said(), "dev\n");

    // The database refuses the change: the file keeps the name, so no start renames the
    // account.
    db.execute_unprepared(
        "CREATE TRIGGER settings_refused BEFORE UPDATE ON settings
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .await
    .unwrap();
    let failed = record::Model::change(db, Some(&account), both()).await;
    assert!(failed.is_err());
    db.execute_unprepared("DROP TRIGGER settings_refused")
        .await
        .unwrap();
    assert_eq!(kept().await, ("dev".to_string(), "~/git".to_string()));
    assert_eq!(said(), "dev\n");

    // The file can't be written: the record keeps all that it had.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let failed = record::Model::change(db, Some(&account), both()).await;
    assert!(failed.is_err());
    assert_eq!(kept().await, ("dev".to_string(), "~/git".to_string()));
    // A change with no name needs no file.
    let saved = record::Model::change(db, Some(&account), repos_dir("~/src")).await;
    assert_eq!(saved.unwrap().unwrap().repos_dir, "~/src");

    // With the file's place free again, both have the name.
    fs::remove_dir(&file).unwrap();
    let saved = record::Model::change(db, Some(&account), both()).await;
    assert_eq!(saved.unwrap().unwrap().username, "next-name");
    assert_eq!(
        kept().await,
        ("next-name".to_string(), "/srv/clones".to_string())
    );
    assert_eq!(said(), "next-name\n");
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
    assert_eq!(saved.unwrap().unwrap().username, "");
    let saved = record::Model::change(db, None, username("root")).await;
    assert_eq!(saved.unwrap().unwrap().username, "root");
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
