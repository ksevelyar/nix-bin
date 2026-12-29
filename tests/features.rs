mod support;

use std::collections::BTreeSet;
use std::process::Command;
use support::{Environment, Result, client, run};

#[test]
fn user_publishes_package_from_current_system() -> Result<()> {
    let environment = Environment::start()?;

    run(client()?
        .args([
            "publish",
            "--server",
            &environment.cache_url,
            "--token",
            support::UPLOAD_TOKEN,
            &environment.package,
        ])
        .env("NIX_REMOTE", &environment.publisher_store))?;

    let references = run(Command::new("nix-store").args([
        "--store",
        &environment.cache_url,
        "--query",
        "--references",
        &environment.package,
    ]))?;
    assert_eq!(
        references.lines().collect::<BTreeSet<_>>(),
        environment.references.lines().collect::<BTreeSet<_>>()
    );

    run(Command::new("nix").args([
        "copy",
        "--from",
        &environment.cache_url,
        "--to",
        &environment.consumer_store,
        "--option",
        "trusted-public-keys",
        &environment.public_key,
        "--option",
        "substituters",
        "",
        &environment.package,
    ]))?;
    let closure = run(Command::new("nix-store").args([
        "--store",
        &environment.consumer_store,
        "--query",
        "--requisites",
        &environment.package,
    ]))?;
    assert_eq!(
        closure.lines().collect::<BTreeSet<_>>(),
        environment.closure.lines().collect::<BTreeSet<_>>()
    );
    Ok(())
}

#[test]
fn user_uses_package_from_binary_cache() -> Result<()> {
    let environment = Environment::start()?;
    run(client()?
        .args([
            "publish",
            "--server",
            &environment.cache_url,
            "--token",
            support::UPLOAD_TOKEN,
            &environment.package,
        ])
        .env("NIX_REMOTE", &environment.publisher_store))?;

    run(Command::new("nix").args([
        "copy",
        "--from",
        &environment.cache_url,
        "--to",
        &environment.consumer_store,
        "--option",
        "trusted-public-keys",
        &environment.public_key,
        "--option",
        "substituters",
        "",
        &environment.package,
    ]))?;
    run(Command::new("nix").args([
        "store",
        "verify",
        "--store",
        &environment.consumer_store,
        "--recursive",
        "--option",
        "trusted-public-keys",
        &environment.public_key,
        &environment.package,
    ]))?;
    let closure = run(Command::new("nix-store").args([
        "--store",
        &environment.consumer_store,
        "--query",
        "--requisites",
        &environment.package,
    ]))?;
    assert_eq!(
        closure.lines().collect::<BTreeSet<_>>(),
        environment.closure.lines().collect::<BTreeSet<_>>()
    );

    let executable = environment
        .consumer
        .join(environment.package.trim_start_matches('/'))
        .join("bin/opossum-message");
    let message = run(&mut Command::new(executable))?;
    assert_eq!(message, "The opossum screams from the bin...");
    Ok(())
}
