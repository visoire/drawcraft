use super::*;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("drawcraft-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A read folder holding a library with one notebook called "Biology".
fn library(name: &str) -> (Folder, PathBuf) {
    let folder = Folder::new(name);
    let dir = folder.0.join("lib");
    let mut session = Session::open_library(dir.clone());
    session
        .execute("notebook.create", &json!({ "title": "Biology" }))
        .unwrap();
    session
        .execute(
            "text.insert",
            &json!({ "text": "Cells have a nucleus.", "x": 80, "y": 80 }),
        )
        .unwrap();
    session.save_library().unwrap();
    (folder, dir)
}

fn server(folder: &Folder, write: bool) -> Server {
    Server::new(&folder.0, write.then_some(folder.0.as_path())).unwrap()
}

fn on_lib(mut args: Value) -> Value {
    args["library"] = json!("lib");
    args["notebook"] = json!("Biology");
    args
}

fn page(server: &mut Server) -> Value {
    server
        .call("read_page", &on_lib(json!({ "page": 0 })))
        .unwrap()
}

#[test]
fn the_protocol_answers_initialize_and_lists_its_tools() {
    let (folder, _) = library("protocol");
    let mut server = server(&folder, false);
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        "nonsense\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#,
        "\n",
    );
    let mut output = Vec::new();
    server.serve(&mut input.as_bytes(), &mut output).unwrap();
    let answers: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), 4);
    assert_eq!(answers[0]["result"]["protocolVersion"], json!("2025-06-18"));
    let names: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "list_notebooks",
            "read_page",
            "search_notes",
            "create_flashcards",
            "append_text",
            "undo_last_change"
        ]
    );
    assert_eq!(answers[2]["error"]["code"], json!(-32700));
    assert_eq!(answers[3]["error"]["code"], json!(-32601));
}

#[test]
fn reading_and_searching_change_nothing() {
    let (folder, dir) = library("read");
    let before = fingerprint(&dir);
    let mut server = server(&folder, false);
    let books = server
        .call("list_notebooks", &json!({ "library": "lib" }))
        .unwrap();
    assert!(books.to_string().contains("Biology"));
    assert_eq!(
        page(&mut server)["texts"][0],
        json!("Cells have a nucleus.")
    );
    let found = server
        .call(
            "search_notes",
            &json!({ "library": "lib", "query": "nucleus" }),
        )
        .unwrap();
    assert_eq!(found["hits"].as_array().unwrap().len(), 1);
    assert_eq!(found["hits"][0]["title"], json!("Biology"));
    assert_eq!(fingerprint(&dir), before);
}

#[test]
fn writes_are_saved_and_can_be_taken_back() {
    let (folder, _) = library("write");
    let mut server = server(&folder, true);
    server
        .call(
            "append_text",
            &on_lib(json!({ "page": 0, "text": "Added line" })),
        )
        .unwrap();
    assert_eq!(page(&mut server)["texts"][1], json!("Added line"));
    let cards = json!([{ "front": "Q1", "back": "A1" }, { "front": "Q2", "back": "A2" }]);
    server
        .call(
            "create_flashcards",
            &on_lib(json!({ "page": 0, "cards": cards })),
        )
        .unwrap();
    assert_eq!(page(&mut server)["flashcards"].as_array().unwrap().len(), 2);

    server
        .call("undo_last_change", &json!({ "library": "lib" }))
        .unwrap();
    assert_eq!(page(&mut server)["flashcards"].as_array().unwrap().len(), 0);
    server
        .call("undo_last_change", &json!({ "library": "lib" }))
        .unwrap();
    assert_eq!(page(&mut server)["texts"].as_array().unwrap().len(), 1);
    assert!(
        server
            .call("undo_last_change", &json!({ "library": "lib" }))
            .is_err()
    );
}

#[test]
fn paths_outside_the_folders_are_refused() {
    let (folder, dir) = library("paths");
    let (other, other_dir) = library("outside");
    let mut server = server(&folder, true);
    let absolute = other_dir.display().to_string();
    for bad in [
        "..",
        "lib/../..",
        absolute.as_str(),
        "C:\\Windows",
        "C:",
        "/",
        "missing",
    ] {
        let args = json!({ "library": bad, "notebook": "Biology", "page": 0, "text": "x" });
        assert!(server.call("append_text", &args).is_err(), "{bad}");
    }
    // A link inside the read folder that points elsewhere.
    let link = folder.0.join("linked");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&other_dir, &link).is_ok();
    #[cfg(windows)]
    // A junction needs no special rights, unlike a symbolic link.
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&other_dir)
        .output()
        .is_ok_and(|out| out.status.success());
    assert!(made, "the link could not be made");
    let refused = server.call("list_notebooks", &json!({ "library": "linked" }));
    assert!(refused.is_err(), "{refused:?}");

    // Writing needs the write folder to contain the library.
    let mut reader = Server::new(&folder.0, None).unwrap();
    let args = on_lib(json!({ "page": 0, "text": "x" }));
    let before = fingerprint(&dir);
    assert!(reader.call("append_text", &args).is_err());
    let mut elsewhere = Server::new(&folder.0, Some(&other.0)).unwrap();
    assert!(elsewhere.call("append_text", &args).is_err());
    assert_eq!(fingerprint(&dir), before);
}

#[test]
fn limits_are_enforced() {
    let (folder, _) = library("limits");
    let mut server = server(&folder, true);
    let long = "x".repeat(MAX_APPEND_CHARS + 1);
    for args in [
        on_lib(json!({ "page": 0, "text": long })),
        on_lib(json!({ "page": 0, "text": "  " })),
        on_lib(json!({ "page": 9, "text": "x" })),
    ] {
        assert!(server.call("append_text", &args).is_err());
    }
    let cards = vec![json!({ "front": "q", "back": "a" }); MAX_CARDS_PER_CALL + 1];
    let args = on_lib(json!({ "cards": cards }));
    assert!(server.call("create_flashcards", &args).is_err());

    let mut refused = None;
    for _ in 0..=MAX_CALLS_PER_MINUTE {
        refused = server
            .call("list_notebooks", &json!({ "library": "lib" }))
            .err();
    }
    assert_eq!(refused.as_deref(), Some("too many calls; wait a minute"));
}
