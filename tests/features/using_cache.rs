use super::support::{Client, Fixture, Result, Server, run};
use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

#[test]
fn user_configures_storage_directory_through_environment_variable() -> Result<()> {
    let server = Server::start(&[], None)?;
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "cached package")?;
    let package = fixture.add_file(&file)?;
    run(&mut Client::create(&server, &fixture)?.publish(&package))?;

    let hash = package
        .strip_prefix("/nix/store/")
        .ok_or("invalid store path")?
        .split_once('-')
        .ok_or("invalid store path")?
        .0;
    assert!(
        server
            .get_storage_path()
            .join(format!("{hash}.narinfo"))
            .is_file()
    );
    assert!(
        fs::read_dir(server.get_storage_path().join("nar"))?
            .next()
            .is_some()
    );
    Ok(())
}

#[test]
fn user_uses_unsigned_package_signed_by_cache_server() -> Result<()> {
    let fixture = Fixture::create()?;
    let package = fixture.build_unsigned_opossum()?;
    let source_info = run(Command::new("nix").args([
        "path-info",
        "--store",
        &fixture.publisher_store,
        "--json",
        "--json-format",
        "1",
        "--sigs",
        &package,
    ]))?;
    let source_info: serde_json::Value = serde_json::from_str(&source_info)?;
    assert_eq!(
        source_info[&package]["signatures"]
            .as_array()
            .ok_or("missing signatures")?
            .len(),
        0
    );
    assert!(source_info[&package]["ca"].is_null());
    let server = Server::start(&[], None)?;
    run(&mut Client::create(&server, &fixture)?.publish(&package))?;

    let hash = package
        .strip_prefix("/nix/store/")
        .ok_or("invalid store path")?
        .split_once('-')
        .ok_or("invalid store path")?
        .0;
    let stored_metadata =
        fs::read_to_string(server.get_storage_path().join(format!("{hash}.narinfo")))?;
    assert!(
        !stored_metadata
            .lines()
            .any(|line| line.starts_with("Sig: test-server:"))
    );
    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &server.public_key,
        "--option",
        "substituters",
        "",
        &package,
    ]))?;
    run(Command::new("nix").args([
        "store",
        "verify",
        "--store",
        &fixture.consumer_store,
        "--recursive",
        "--option",
        "trusted-public-keys",
        &server.public_key,
        &package,
    ]))?;
    let executable = fixture
        .consumer
        .join(package.trim_start_matches('/'))
        .join("bin/opossum-message");
    assert_eq!(
        run(&mut Command::new(executable))?,
        "The opossum screams from the bin..."
    );
    Ok(())
}

#[test]
fn user_uses_package_from_binary_cache() -> Result<()> {
    let fixture = Fixture::create()?;
    let package = fixture.build_opossum()?;
    let server = Server::start(&[], None)?;
    let client = Client::create(&server, &fixture)?;
    let expected_closure = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--requisites",
        &package,
    ]))?;
    run(&mut client.publish(&package))?;

    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &fixture.public_key,
        "--option",
        "substituters",
        "",
        &package,
    ]))?;
    run(Command::new("nix").args([
        "store",
        "verify",
        "--store",
        &fixture.consumer_store,
        "--recursive",
        "--option",
        "trusted-public-keys",
        &fixture.public_key,
        &package,
    ]))?;
    let closure = run(Command::new("nix-store").args([
        "--store",
        &fixture.consumer_store,
        "--query",
        "--requisites",
        &package,
    ]))?;
    assert_eq!(
        closure.lines().collect::<BTreeSet<_>>(),
        expected_closure.lines().collect::<BTreeSet<_>>()
    );

    let executable = fixture
        .consumer
        .join(package.trim_start_matches('/'))
        .join("bin/opossum-message");
    let message = run(&mut Command::new(executable))?;
    assert_eq!(message, "The opossum screams from the bin...");
    Ok(())
}
