use super::matching::comparison_sources;
use super::outputs::append_text;
use super::persistence::imported_status;
use super::rendering::render_control_chars;
use super::*;
use crate::notebook;
use std::time::Instant;

fn cell(kernel: &str, source: &str) -> Cell {
    Cell {
        id: 1,
        buf: 1,
        kernel: kernel.into(),
        begin: [0, 0],
        end: [0, source.len()],
        source: source.into(),
        notebook_id: None,
        outputs: vec![],
        html_revision: 0,
        count: Value::Null,
        status: "done",
        success: true,
        old: false,
        deleted: false,
        clear_next: false,
        started: None,
        elapsed: 0.0,
    }
}

#[test]
fn progress_and_unicode_render_like_terminal_text() {
    assert_eq!(render_control_chars("abc\rXY"), "XYc");
    assert_eq!(render_control_chars("abc\x08\x08XY"), "aXY");
    assert_eq!(render_control_chars("λβγ\r🙂"), "🙂βγ");
}

#[test]
fn source_comparison_groups_every_source_by_kernel_language() {
    let python = cell("python3", "print(1) # current");
    let r = cell("ir", "x <- 1 # current");
    let cells = vec![&python, &r];
    let notebook = vec![
        json!({"cell_type":"code", "source":"print(1) # saved"}),
        json!({"cell_type":"markdown", "source":"ignored"}),
        json!({"cell_type":"code", "source":"x <- 1 # saved"}),
    ];
    let languages = HashMap::from([
        ("python3".into(), "python".into()),
        ("ir".into(), "r".into()),
    ]);

    let comparison = comparison_sources(&cells, &notebook, &languages).0;
    assert_eq!(
        comparison.keys().cloned().collect::<Vec<_>>(),
        ["python", "r"]
    );
    for sources in comparison.values() {
        assert_eq!(sources.len(), 4);
        assert!(sources.contains(&python.source));
        assert!(sources.contains(&r.source));
        assert!(sources.contains(&"print(1) # saved".into()));
        assert!(sources.contains(&"x <- 1 # saved".into()));
    }
}

#[test]
fn imported_cells_without_an_execution_count_are_new() {
    assert_eq!(imported_status(&Value::Null), "new");
    assert_eq!(imported_status(&json!(0)), "new");
    assert_eq!(imported_status(&json!(1)), "done");
}

fn runtime_engine() -> Engine {
    // Text-only runtime checks do not call the converter.
    Engine::new("/bin/cat".into(), Path::new("/dev/null")).unwrap()
}

fn runtime_message(kind: &str, parent: &str, content: Value) -> Value {
    json!({"header":{"msg_type":kind}, "parent_header":{"msg_id":parent}, "content":content})
}

#[test]
fn runtime_outputs_survive_errors_and_stream_views_stay_current() {
    {
        let directory = tempfile::tempdir().unwrap();
        let spec = directory.path().join("kernel.json");
        std::fs::write(
            &spec,
            json!({"argv":["/usr/bin/true"],"language":"r"}).to_string(),
        )
        .unwrap();
        let mut engine = runtime_engine();
        engine.kernels.insert(
            "test".into(),
            Kernel::start("test", None, false, Some(&spec), None).unwrap(),
        );
        engine.attached.insert(1, vec!["test".into()]);
        engine.attached.insert(2, vec!["test".into()]);
        engine.languages.insert("test".into(), "r".into());
        let details = json!({"kernel":"original-spec", "python":"/project/bin/R", "cwd":"/project", "reason":"manual"});
        engine.kernel_details.insert("test".into(), details.clone());
        let mut running = cell("test", "print(1)");
        running.status = "running";
        running.started = Some(Instant::now());
        running.count = json!(7);
        running.clear_next = true;
        running.outputs =
            vec![json!({"output_type":"stream", "name":"stdout", "text":"unsaved\n"})];
        let mut completed = cell("test", "print(2)");
        completed.id = 2;
        completed.buf = 2;
        completed.outputs = vec![
            json!({"output_type":"display_data", "data":{"text/html":"<b>unsaved</b>", "text/plain":"unsaved"}, "metadata":{"custom":true}, "transient":{"display_id":"display"}}),
        ];
        let original_outputs = [running.outputs.clone(), completed.outputs.clone()];
        engine.cells = vec![running, completed];
        engine.requests.insert("running".into(), 1);
        engine.requests.insert("completed".into(), 2);
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while engine.kernels.contains_key("test") && Instant::now() < deadline {
            engine.poll().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!engine.kernels.contains_key("test"));
        assert!(engine.requests.is_empty());
        assert_eq!(engine.attached[&1], ["test"]);
        assert_eq!(engine.attached[&2], ["test"]);
        assert_eq!(engine.languages["test"], "r");
        assert_eq!(engine.state()["details"]["test"], details);
        for (cell, outputs) in engine.cells.iter().zip(original_outputs) {
            assert_eq!(cell.outputs, outputs);
            assert_eq!(cell.status, "done");
            assert!(cell.old);
        }
        assert!(!engine.cells[0].success);
        assert!(!engine.cells[0].clear_next);
        assert!(engine.cells[0].started.is_none());
        assert!(engine.cells[1].success);
        let events = engine.events().unwrap();
        assert!(events.iter().any(|event| event["event"] == "state"));
        assert_eq!(
            events
                .iter()
                .filter(|event| event["event"] == "cells")
                .count(),
            2
        );
        let snapshot = directory.path().join("saved.json");
        engine
            .save(&json!({"buf":1,"path":snapshot,"lines":["print(1)"]}))
            .unwrap();
        let saved = notebook::read_json(&snapshot).unwrap();
        assert_eq!(saved["kernel"], "original-spec");
        assert_eq!(saved["cells"][0]["execution_count"], 7);
        assert_eq!(
            saved["cells"][0]["chunks"][0]["data"]["text/plain"],
            "unsaved\n"
        );
        // Late replies cannot mutate preserved results after the terminal event.
        engine.handle_message(
            "test",
            &runtime_message("stream", "running", json!({"name":"stdout","text":"late"})),
        );
        assert_eq!(engine.cells[0].outputs[0]["text"], "unsaved\n");
        engine.attached.get_mut(&2).unwrap().push("test".into());
        engine.attached.insert(3, vec!["unrelated".into()]);
        let preserved: Vec<_> = engine
            .cells
            .iter()
            .map(|cell| (cell.outputs.clone(), cell.count.clone()))
            .collect();
        let replacement = engine
            .dispatch(
                "init",
                &json!({"buf":1,"kernel":"project",
        "python":"/usr/bin/true","replace":"test"}),
            )
            .unwrap();
        let replacement = replacement.as_str().unwrap();
        assert_eq!(engine.state()["details"][replacement]["kernel"], "project");
        assert!(engine.state()["details"].get("test").is_none());
        assert_eq!(engine.attached[&1], [replacement]);
        assert_eq!(engine.attached[&2], [replacement]);
        assert_eq!(engine.attached[&3], ["unrelated"]);
        for (cell, (outputs, count)) in engine.cells.iter().zip(preserved) {
            assert_eq!(cell.kernel, replacement);
            assert_eq!(cell.outputs, outputs);
            assert_eq!(cell.count, count);
        }
        let events = engine.events().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event["event"] == "cells")
                .count(),
            2
        );
        engine
            .dispatch(
                "init",
                &json!({"buf":1,"kernel":"project",
        "python":"/usr/bin/true","replace":replacement}),
            )
            .unwrap();
        assert_eq!(engine.attached[&2], [replacement]);
        assert_eq!(engine.cells[1].kernel, replacement);
    }
    {
        let mut original = String::with_capacity(100_000);
        original.push_str("start\r");
        let allocation = original.as_ptr();
        let mut previous = Value::String(original);
        for _ in 0..10_000 {
            append_text(&mut previous, &json!("λ\n"));
        }
        assert_eq!(
            previous.as_str().unwrap(),
            format!("start\r{}", "λ\n".repeat(10_000))
        );
        let Value::String(value) = previous else {
            panic!("stream stopped being text")
        };
        assert_eq!(value.as_ptr(), allocation);
        let mut imported = json!(["first\n", "second"]);
        append_text(&mut imported, &json!(["\r", ["λ", "\n"]]));
        assert_eq!(imported, "first\nsecond\rλ\n");
    }
    {
        let mut engine = runtime_engine();
        let mut first = cell("test", "one");
        first.outputs = vec![json!({"output_type":"stream","name":"stdout","text":"one"})];
        let mut second = cell("test", "two");
        second.id = 2;
        second.begin = [1, 0];
        second.end = [1, 3];
        second.outputs = vec![json!({"output_type":"stream","name":"stdout","text":"two"})];
        engine.cells = vec![first, second];
        engine.requests.insert("one".into(), 1);
        engine.dirty.insert(1);
        assert_eq!(
            engine.events().unwrap()[0]["cells"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        engine.handle_message(
            "test",
            &runtime_message("stream", "one", json!({"name":"stdout","text":" added"})),
        );
        assert!(!engine.rendered.contains(&1));
        assert!(engine.rendered.contains(&2));
        let events = engine.events().unwrap();
        assert_eq!(events[0]["order"], json!([1, 2]));
        let views = events[0]["cells"].as_array().unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0]["lines"], json!(["one added"]));
        engine.sync_positions(&json!({"positions":[
            {"id":"2","source":"ignored"},
            {"id":99,"source":"unknown"},
            {"source":"missing"},
            {"id":2,"begin":[1,0],"end":[1,3],"source":"new"},
            {"id":2,"begin":[2,0],"end":[2,3]}
        ]}));
        assert!(!engine.rendered.contains(&2));
        assert_eq!(engine.cells[0].source, "one");
        assert_eq!(engine.cells[1].source, "new");
        assert_eq!(engine.cells[1].begin, [2, 0]);
        engine
            .dispatch("options", &json!({"show_mimetype_debug":true}))
            .unwrap();
        assert!(engine.rendered.is_empty());
        assert!(engine.dirty.contains(&1));
        engine.events().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let spec = directory.path().join("kernel.json");
        std::fs::write(
            &spec,
            json!({"argv":["/bin/sleep","60"],"language":"r"}).to_string(),
        )
        .unwrap();
        engine.kernels.insert(
            "rebound".into(),
            Kernel::start("rebound", None, false, Some(&spec), None).unwrap(),
        );
        engine
            .dispatch("init", &json!({"buf":1,"kernel":"rebound","shared":true}))
            .unwrap();
        let events = engine.events().unwrap();
        let views = &events
            .iter()
            .find(|event| event["event"] == "cells")
            .unwrap()["cells"];
        assert_eq!(views[1]["id"], 2);
        assert_eq!(views[1]["kernel"], "rebound");
    }
    {
        let directory = tempfile::tempdir().unwrap();
        let spec = directory.path().join("kernel.json");
        std::fs::write(
            &spec,
            json!({"argv":["/bin/sleep","60"],"language":"r"}).to_string(),
        )
        .unwrap();
        let mut engine = runtime_engine();
        engine.kernels.insert(
            "test".into(),
            Kernel::start("test", None, false, Some(&spec), None).unwrap(),
        );
        engine.attached.insert(1, vec!["test".into()]);
        let mut pending = cell("test", "one");
        pending.status = "hold";
        engine.cells.push(pending);
        engine.requests.insert("one".into(), 1);
        engine.handle_message(
            "test",
            &runtime_message("transport_error", "", json!({"error":"bad frame"})),
        );
        assert!(engine.kernels.contains_key("test"));
        assert_eq!(engine.attached[&1], ["test"]);
        assert_eq!(engine.requests["one"], 1);
        assert!(!engine.cells[0].old);
        assert!(!engine.cells[0].success);
    }
    {
        let mut engine = runtime_engine();
        engine.cells.push(cell("test", "one"));
        engine.requests.insert("one".into(), 1);
        for (name, text) in [
            ("stdout", "one"),
            ("stdout", " two"),
            ("stderr", "error"),
            ("stdout", "three"),
        ] {
            engine.handle_message(
                "test",
                &runtime_message("stream", "one", json!({"name":name,"text":text})),
            );
        }
        assert_eq!(engine.cells[0].outputs.len(), 3);
        assert_eq!(engine.cells[0].outputs[0]["text"], "one two");
        assert_eq!(engine.cells[0].outputs[1]["text"], "error");
        assert_eq!(engine.cells[0].outputs[2]["text"], "three");
        engine.handle_message(
            "test",
            &runtime_message("clear_output", "one", json!({"wait":true})),
        );
        assert_eq!(engine.cells[0].outputs.len(), 3);
        engine.handle_message(
            "test",
            &runtime_message(
                "stream",
                "one",
                json!({"name":"stdout","text":"replacement"}),
            ),
        );
        assert_eq!(engine.cells[0].outputs.len(), 1);
        assert_eq!(engine.cells[0].outputs[0]["text"], "replacement");
    }
}

fn jupytext(engine: &mut Engine, params: &Value) -> Result<Value> {
    engine.jupytext(params, params["action"].as_str().unwrap_or("info"))
}

fn save_engine() -> Result<Engine> {
    Engine::new(
        std::env::var("IPYNB_TEST_PYTHON").unwrap_or_else(|_| "python3".into()),
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("converter.py"),
    )
}

fn positioned_for(
    engine: &mut Engine,
    buf: u64,
    buffer: &str,
) -> Result<super::matching::PositionedSources> {
    let starts: Vec<_> = engine
        .cells
        .iter()
        .filter(|cell| cell.buf == buf)
        .map(|cell| (cell.id, cell.begin))
        .collect();
    super::matching::positioned_sources(&mut engine.converter, buffer, &starts, None)
}

#[test]
fn misplaced_jupytext_markdown_recovers_without_losing_source() -> Result<()> {
    let directory = save_directory()?;
    let path = directory.path().join("recovered.ipynb");
    let source = "---\njupyter:\n  jupytext:\n    text_representation:\n      extension: .md\n      format_name: markdown\n---\n\n# Notes\n\n```python\nprint(42)\n```\n";
    std::fs::write(&path, source)?;
    let mut engine = save_engine()?;
    let readonly = engine.read(&json!({"path":path,"readonly":true}))?;
    assert_eq!(std::fs::read_to_string(&path)?, source);
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 1);
    assert_eq!(readonly["recovery_pending"], true);
    let recovered = engine.read(&json!({"path":path}))?;
    assert_eq!(
        std::fs::read_to_string(recovered["recovery_backup"].as_str().unwrap())?,
        source
    );
    assert_eq!(recovered["text"], readonly["text"]);
    let notebook = notebook::read_json(&path)?;
    assert_eq!(notebook["cells"].as_array().unwrap().len(), 2);
    assert_eq!(text(&notebook["cells"][1]["source"]), "print(42)");
    let lines: Vec<_> = recovered["text"].as_str().unwrap().split('\n').collect();
    let row = lines.iter().position(|line| *line == "```python").unwrap() + 1;
    engine.import(
        &json!({"path":path,"buf":1,"lines":lines,
        "spans":[{"begin":[row,0],"end":[row,lines[row].len()]}]}),
        true,
        false,
    )?;
    assert_eq!(engine.cells.len(), 1);
    engine.write(&json!({"path":path,"buf":1,"text":recovered["text"],
        "mtime":notebook::file_mtime(&path)?}))?;
    assert_eq!(notebook::read_json(&path)?["cells"], notebook["cells"]);
    for invalid in [
        "{broken",
        "# ordinary markdown",
        "---\njupyter:\n  kernelspec: {}\n---\n",
    ] {
        std::fs::write(&path, invalid)?;
        assert!(engine.read(&json!({"path":path})).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, invalid);
    }
    Ok(())
}

#[test]
fn initial_preview_reuses_verified_conversion_without_guessing_spans() -> Result<()> {
    let directory = save_directory()?;
    let path = directory.path().join("cached.ipynb");
    let notebook = json!({"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[
        {"id":"one","cell_type":"code","metadata":{},"source":"print(1)","execution_count":1,
         "outputs":[{"output_type":"stream","name":"stdout","text":"one\n"}]},
        {"id":"example","cell_type":"markdown","metadata":{},"source":"An example:\n\n```python\n\n```"},
        {"id":"empty","cell_type":"code","metadata":{},"source":"","execution_count":2,"outputs":[]},
        {"id":"two","cell_type":"code","metadata":{},"source":"print(1)","execution_count":3,
         "outputs":[{"output_type":"stream","name":"stdout","text":"two\n"}]}]});
    notebook::write_atomic(&path, &notebook, None)?;
    let original = std::fs::read(&path)?;
    let mut engine = save_engine()?;
    let result = engine.read(&json!({"path":path,"template":""}))?;
    let lines: Vec<_> = result["text"].as_str().unwrap().split('\n').collect();
    let spans: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("```python"))
        .map(|(row, _)| json!({"begin":[row+1,0],"end":[row+1,lines[row+1].len()]}))
        .collect();
    assert_eq!(spans.len(), 4);
    engine.converter = Converter::new("/missing/ipynb/python", Path::new("unused"));
    let params = json!({"path":path,"buf":1,"preview":true,"lines":lines,"spans":spans});
    engine.import(&params, true, false)?;
    assert_eq!(engine.cells.len(), 3);
    assert_eq!(text(&engine.cells[0].outputs[0]["text"]), "one\n");
    assert_eq!(text(&engine.cells[2].outputs[0]["text"]), "two\n");
    // Once consumed, or if the buffer changed, use Jupytext's full span resolution.
    assert!(engine.import(&params, true, false).is_err());
    let mut engine = save_engine()?;
    engine.read(&json!({"path":path,"template":""}))?;
    engine.converter = Converter::new("/missing/ipynb/python", Path::new("unused"));
    let mut changed = params.clone();
    changed["lines"][0] = json!("changed");
    assert!(engine.import(&changed, true, false).is_err());
    assert_eq!(std::fs::read(&path)?, original);
    Ok(())
}

fn save_directory() -> Result<tempfile::TempDir> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".tmp");
    std::fs::create_dir_all(&root)?;
    Ok(tempfile::Builder::new()
        .prefix("save-check-")
        .tempdir_in(root)?)
}

#[test]
fn jupytext_config_pair_sync_and_export_keep_outputs_and_reject_conflicts() -> Result<()> {
    let directory = save_directory()?;
    let path = directory.path().join("paired.ipynb");
    let script = directory.path().join("paired.py");
    std::fs::write(
        directory.path().join("jupytext.toml"),
        "formats = 'ipynb,py:percent'\ncell_metadata_filter = 'all'\n",
    )?;
    let mut engine = save_engine()?;
    let config = directory.path().join("jupytext.toml");
    let settings = std::fs::read_to_string(&config)?;
    let modified = std::fs::metadata(&config)?.modified()?;
    let source = "# First\n\n# Second\n\n```python\nprint(1)\n```";
    let parsed = engine.converter.convert_at(source, None, Some(&path))?;
    assert_eq!(parsed["cells"].as_array().unwrap().len(), 2);
    for source in ["```python\nprint(2)\n```", "```python\nprint(3)\n```"] {
        engine.converter.call(&json!({
            "op":"convert", "text":source, "existing":null,
            "path":path, "cache":"positions",
        }))?;
    }
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?,
        parsed,
        "the first parse remains correct after three cache entries"
    );
    let uncached = engine.converter.call(&json!({
        "op":"convert", "text":"```python\nprint(9)\n```", "existing":null,
        "path":path, "cache":false,
    }))?;
    assert_eq!(text(&uncached["cells"][0]["source"]), "print(9)");
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?,
        parsed
    );
    let oversized = format!("# {}\n\n```python\nprint(99)\n```", "x".repeat(1_000_001));
    engine.converter.convert_at(&oversized, None, Some(&path))?;
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?,
        parsed,
        "an over-budget parse leaves existing cache entries intact"
    );
    let large_a = format!("# {}\n\n```python\nprint(4)\n```", "a".repeat(400_000));
    let large_b = format!("# {}\n\n```python\nprint(5)\n```", "b".repeat(400_000));
    let large_c = format!("# {}\n\n```python\nprint(6)\n```", "c".repeat(400_000));
    let first_large_a = engine.converter.convert_at(&large_a, None, Some(&path))?;
    for text in [&large_b, &large_c] {
        engine.converter.call(&json!({
            "op":"convert", "text":text, "existing":null,
            "path":path, "cache":"positions",
        }))?;
    }
    let retained_large_a = engine.converter.convert_at(&large_a, None, Some(&path))?;
    assert_eq!(
        first_large_a["cells"][0]["id"], retained_large_a["cells"][0]["id"],
        "position-only parses must not evict ordinary notebook input"
    );
    std::fs::write(&config, format!("{settings}split_at_heading = true\n"))?;
    std::fs::File::options()
        .write(true)
        .open(&config)?
        .set_times(std::fs::FileTimes::new().set_modified(modified))?;
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?["cells"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    std::fs::remove_file(&config)?;
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?["cells"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    std::fs::write(&config, "split_at_heading = [invalid")?;
    assert!(
        engine
            .converter
            .call(&json!({
                "op":"convert", "text":"```python\nprint(9)\n```", "existing":null,
                "path":path, "cache":false,
            }))
            .is_err()
    );
    assert!(
        engine
            .converter
            .convert_at(source, None, Some(&path))
            .is_err()
    );
    std::fs::write(&config, &settings)?;
    let normal = engine.converter.convert_at(source, None, Some(&path))?;
    assert_eq!(normal["cells"][1]["source"], parsed["cells"][1]["source"]);
    assert_eq!(normal["cells"][1]["outputs"], parsed["cells"][1]["outputs"]);
    let mut existing = parsed.clone();
    existing["cells"][1]["outputs"] =
        json!([{"output_type":"stream","name":"stdout","text":"kept\n"}]);
    existing["cells"][1]["execution_count"] = json!(7);
    let merged = engine
        .converter
        .convert_at(source, Some(existing), Some(&path))?;
    assert_eq!(text(&merged["cells"][1]["outputs"][0]["text"]), "kept\n");
    assert_eq!(merged["cells"][1]["execution_count"], 7);
    assert_eq!(
        engine.converter.convert_at(source, None, Some(&path))?["cells"][1]["outputs"],
        json!([])
    );
    let (buffer, mtime) = save_duplicate_fixture(&mut engine, &path)?;
    let read = engine.read(&json!({"path":path}))?;
    assert!(text(&read["text"]).contains("custom="));
    let mut params = json!({"path":path,"buf":1,"text":buffer,"mtime":mtime});
    engine.cells[0].status = "running";
    let saved = engine.write(&params)?;
    assert_eq!(text(&saved["text"]), buffer);
    engine.cells[0].status = "done";
    assert!(std::fs::read_to_string(&script)?.contains("# %%"));
    assert_eq!(
        text(&notebook::read_json(&path)?["cells"][2]["outputs"][0]["text"]),
        "new\n"
    );
    let notebook = notebook::read_json(&path)?;
    let sync_plan = engine.converter.call(&json!({
        "op":"jupytext_action", "path":path, "action":"sync", "source":script,
        "notebook":notebook
    }))?;
    let save_plan = engine.converter.call(&json!({
        "op":"jupytext_action", "path":path, "action":"save", "source":script,
        "notebook":notebook
    }))?;
    for field in ["metadata", "pairs", "writes", "config", "version"] {
        assert_eq!(save_plan[field], sync_plan[field], "plan field {field}");
    }
    assert!(sync_plan["text"].is_string());
    assert!(save_plan.get("text").is_none());
    params["mtime"] = saved["mtime"].clone();

    let compared = engine.converter.read(&path, Path::new(""))?;
    let original = std::fs::read(&path)?;
    let external =
        std::fs::read_to_string(&script)? + "\n# %% [markdown]\n# Edited outside Neovim\n";
    std::fs::write(&script, &external)?;
    assert!(
        engine
            .remember_pairs(1, &path, &compared)
            .unwrap_err()
            .to_string()
            .contains("changed on disk")
    );
    let error = engine.write(&params).unwrap_err();
    assert!(
        error.to_string().contains("Paired files changed"),
        "{error:#}"
    );
    assert_eq!(std::fs::read(&path)?, original);
    assert_eq!(std::fs::read_to_string(&script)?, external);
    params["action"] = json!("sync");
    params["source"] = json!(script);
    let synced = jupytext(&mut engine, &params)?;
    assert!(text(&synced["text"]).contains("Edited outside Neovim"));
    let notebook = notebook::read_json(&path)?;
    assert_eq!(notebook["metadata"]["custom"], "keep");
    assert_eq!(notebook["cells"][0]["id"], "prose");
    assert!(notebook["cells"][0]["attachments"]["tiny.png"].is_object());
    assert_eq!(text(&notebook["cells"][2]["outputs"][0]["text"]), "new\n");
    params["text"] = synced["text"].clone();
    params["mtime"] = synced["mtime"].clone();

    let compatible = std::fs::read_to_string(&script)?;
    let incompatible = compatible
        .lines()
        .map(|line| {
            if line.contains("format_version:") {
                "#       format_version: '99.0'"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(compatible.trim_end(), incompatible.trim_end());
    std::fs::write(&script, &incompatible)?;
    let before_sync = std::fs::read(&path)?;
    assert!(
        jupytext(&mut engine, &params)
            .unwrap_err()
            .to_string()
            .contains("JupytextFormatError")
    );
    assert_eq!(std::fs::read(&path)?, before_sync);
    assert_eq!(std::fs::read_to_string(&script)?, incompatible);
    std::fs::write(&script, compatible)?;
    let restored = jupytext(&mut engine, &params)?;
    params["text"] = restored["text"].clone();
    params["mtime"] = restored["mtime"].clone();

    params["action"] = json!("info");
    let info = jupytext(&mut engine, &params)?;
    assert!(
        info["formats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["format"] == "md:myst")
    );
    assert!(info["config"].as_str().unwrap().ends_with("jupytext.toml"));
    let target = directory.path().join("export.md");
    params["action"] = json!("export");
    params["fmt"] = json!("md:markdown");
    params["target"] = json!(target);
    jupytext(&mut engine, &params)?;
    let exported = std::fs::read(&target)?;
    assert!(jupytext(&mut engine, &params).is_err());
    assert_eq!(std::fs::read(&target)?, exported);

    params["action"] = json!("check");
    params["command"] = json!("true");
    jupytext(&mut engine, &params)?;
    params["action"] = json!("pipe");
    params["command"] = json!("cat");
    let proposed = jupytext(&mut engine, &params)?;
    assert!(text(&proposed["text"]).contains("Edited outside Neovim"));
    assert!(proposed["writes"].as_array().unwrap().is_empty());
    params["command"] = json!("false");
    assert!(jupytext(&mut engine, &params).is_err());

    params["action"] = json!("unpair");
    let unpaired = jupytext(&mut engine, &params)?;
    assert_eq!(
        notebook::read_json(&path)?["metadata"]["jupytext"]["formats"],
        "ipynb"
    );
    assert!(script.is_file());
    assert!(unpaired["mtime"].is_object());
    let fresh_path = directory.path().join("new.ipynb");
    let fresh = engine.read(&json!({"path":fresh_path,
        "template":Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/template.ipynb")}))?;
    engine.write(&json!({"path":fresh_path,"buf":2,"text":fresh["text"],"mtime":null}))?;
    assert!(fresh_path.with_extension("py").is_file());
    let reopened = engine.read(&json!({"path":fresh_path,"buf":2}))?;
    assert_eq!(reopened["paired_changed"], json!([]));
    engine.dispatch("deinit", &json!({"buf":2}))?;
    assert!(engine.paired.contains_key(&fresh_path));
    engine.dispatch("unload", &json!({"buf":2}))?;
    assert!(!engine.paired.contains_key(&fresh_path));
    assert!(engine.paired.contains_key(&path));
    assert!(engine.read_cache.is_none());
    std::fs::remove_file(directory.path().join("jupytext.toml"))?;
    let marker = directory.path().join("executed");
    std::fs::write(
        directory.path().join(".jupytext.py"),
        format!("open({:?}, 'w').write('unsafe')", marker),
    )?;
    assert!(
        engine
            .read(&json!({"path":path}))
            .unwrap_err()
            .to_string()
            .contains("Executable Jupytext config")
    );
    assert!(!marker.exists());
    Ok(())
}

#[test]
fn output_export_rejects_external_inputs_even_when_the_mtime_is_preserved() -> Result<()> {
    let directory = save_directory()?;
    let path = directory.path().join("external.ipynb");
    let mut engine = save_engine()?;
    let (buffer, mtime) = save_duplicate_fixture(&mut engine, &path)?;
    engine.read(&json!({"path":path}))?;
    let modified = std::fs::metadata(&path)?.modified()?;
    let external = std::fs::read_to_string(&path)?.replacen("print(1)", "print(9)", 1);
    std::fs::write(&path, &external)?;
    std::fs::File::options()
        .write(true)
        .open(&path)?
        .set_times(std::fs::FileTimes::new().set_modified(modified))?;
    assert_eq!(
        notebook::file_mtime(&path)?,
        Some(serde_json::from_value(mtime.clone())?)
    );
    let params = json!({"path":path,"buf":1,"overwrite":true,"mtime":mtime,
        "lines":buffer.split('\n').collect::<Vec<_>>()});
    assert!(
        engine
            .export(&params)
            .unwrap_err()
            .to_string()
            .contains("changed on disk")
    );
    assert_eq!(std::fs::read_to_string(&path)?, external);
    assert!(
        engine
            .write(&json!({"path":path,"buf":1,"text":buffer,"mtime":mtime}))
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&path)?, external);
    Ok(())
}

#[cfg(unix)]
#[test]
fn opening_optional_pairs_does_not_run_external_converters() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let directory = save_directory()?;
    let bin = directory.path().join("bin");
    std::fs::create_dir(&bin)?;
    let marker = directory.path().join("external-ran");
    let executable = bin.join("quarto");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    let pandoc = bin.join("pandoc");
    std::fs::copy(&executable, &pandoc)?;
    let wrapper = directory.path().join("python");
    let python = std::env::var("IPYNB_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport PATH='{}':\"$PATH\"\nexec '{}' \"$@\"\n",
            bin.display(),
            python.replace('\'', "'\\''")
        ),
    )?;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))?;
    let path = directory.path().join("optional.ipynb");
    notebook::write_atomic(
        &path,
        &json!({"nbformat":4,"nbformat_minor":5,"cells":[],
        "metadata":{"jupytext":{"formats":"ipynb,qmd"}}}),
        None,
    )?;
    let paired = path.with_extension("qmd");
    std::fs::write(&paired, "---\ntitle: Notebook\n---\n")?;
    let mut engine = Engine::new(
        wrapper.to_string_lossy().into_owned(),
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("converter.py"),
    )?;
    let read = engine.read(&json!({"path":path}))?;
    assert_eq!(read["paired_changed"], json!([paired]));
    assert!(
        read["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("---\n"))
    );
    assert!(!marker.exists());
    let info = engine.jupytext(&json!({"path":path,"buf":1,"text":read["text"]}), "info")?;
    assert!(info["formats"].as_array().is_some_and(|formats| {
        formats
            .iter()
            .any(|format| format["format"] == "md:markdown")
    }));
    assert!(
        marker.exists(),
        "explicit format discovery must retain access to optional tools"
    );
    Ok(())
}

fn save_duplicate_fixture(engine: &mut Engine, path: &Path) -> Result<(String, Value)> {
    let original = json!({"nbformat":4,"nbformat_minor":5,"metadata":{"custom":"keep"},
    "cells":[
        {"id":"prose","cell_type":"markdown","metadata":{"custom":true},
         "source":"print(1)\n\n![image](attachment:tiny.png)",
         "attachments":{"tiny.png":{"image/png":"aGVsbG8="}}},
        {"id":"first","cell_type":"code","metadata":{"custom":"first"},
         "source":"print(1)","execution_count":1,
         "outputs":[{"output_type":"stream","name":"stdout","text":"first\n"}]},
        {"id":"second","cell_type":"code","metadata":{"custom":"second"},
         "source":"print(1)","execution_count":2,
         "outputs":[{"output_type":"stream","name":"stdout","text":"second\n"}]}
    ]});
    let mtime = notebook::write_atomic(path, &original, None)?;
    let buffer = text(&engine.converter.read(path, Path::new(""))?["text"]);
    let row = buffer[..buffer.rfind("print(1)").unwrap()]
        .bytes()
        .filter(|b| *b == b'\n')
        .count();
    let id = engine.new_cell(1, "python3".into(), [row, 0], [row, 8], "print(1)".into())?;
    let cell = engine.cells.iter_mut().find(|cell| cell.id == id).unwrap();
    cell.outputs = vec![json!({"output_type":"stream","name":"stdout","text":"new\n"})];
    cell.count = json!(3);
    engine.attached.insert(1, vec!["python3".into()]);
    Ok((buffer, mtime["mtime"].clone()))
}

#[test]
fn repeated_preview_after_line_deletion_keeps_one_identity() -> Result<()> {
    let directory = save_directory()?;
    let path = directory.path().join("line-deletion.ipynb");
    let mut engine = save_engine()?;
    let buffer = "```python\nprint(1)\nprint(2)\n```\n\n```python\n\n```";
    let mut original = engine.converter.convert(buffer, None)?;
    for cell in original["cells"].as_array_mut().unwrap() {
        cell["metadata"] = json!({"custom":"kept"});
        cell["outputs"] = json!([{"output_type":"stream","name":"stdout","text":"kept\n"}]);
        cell["execution_count"] = json!(7);
    }
    notebook::split_lines(&mut original);
    notebook::write_atomic(&path, &original, None)?;
    let params = json!({"buf":1,"path":path,"lines":buffer.split('\n').collect::<Vec<_>>(),
        "spans":[{"begin":[1,0],"end":[2,8]},{"begin":[6,0],"end":[6,0]}]});
    engine.dispatch("preview", &params)?;
    engine.cells[0].end = [1, 8];
    engine.cells[0].source = "print(2)".into();
    engine.cells[1].begin = [5, 0];
    engine.cells[1].end = [5, 0];
    engine.dispatch("preview", &params)?;
    engine.cells[1].deleted = true;
    engine.write(&json!({"buf":1,"path":path,"text":buffer.split_once("\n\n").unwrap().0}))?;
    assert_eq!(
        notebook::read_json(&path)?["cells"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    engine.cells[1].deleted = false;
    for _ in 0..2 {
        engine.write(&json!({"buf":1,"path":path,"text":buffer}))?;
        assert_eq!(notebook::read_json(&path)?["cells"], original["cells"]);
    }
    assert_eq!(engine.cells.len(), 2);
    engine.cells[0].status = "running";
    let id = engine.cells[0].id;
    assert!(engine.dispatch("preview", &params).is_err());
    assert_eq!(engine.cells[0].id, id);
    engine.cells[1].status = "running";
    assert!(
        engine
            .new_cell(1, "python3".into(), [6, 0], [6, 0], String::new())
            .is_err()
    );
    Ok(())
}

#[test]
fn cell_positions_preserve_conversion_after_line_deletion() -> Result<()> {
    let mut engine = save_engine()?;
    for separator in ['\r', '\u{2028}', '\u{0085}'] {
        let buffer = format!("```python\nvalue = 'a{separator}b'\n```\n\n```python\nprint(2)\n```");
        let positioned = super::matching::positioned_sources(
            &mut engine.converter,
            &buffer,
            &[(1, [1, 0]), (2, [5, 0])],
            None,
        )?;
        assert_eq!(positioned.positions, HashMap::from([(1, 0), (2, 1)]));
        let parsed = engine.converter.convert(&buffer, None)?;
        assert_eq!(
            positioned.sources,
            parsed["cells"]
                .as_array()
                .unwrap()
                .iter()
                .map(|cell| text(&cell["source"]))
                .collect::<Vec<_>>()
        );
    }
    for header in [
        "---\njupyter:\n  jupytext:\n    cell_metadata_filter: '-all'\n---\n\n",
        "---\njupyter:\n  jupytext:\n    cell_metadata_filter: '-all'\n    comment_magics: true\n---\n\n",
    ] {
        for body in [
            "\nprint(2)",
            "\n\nprint(2)",
            "print(2)\n",
            "",
            "\n",
            "# %time print(2)",
            "!ls",
            "# comment",
            "\tprint(2)",
            "x = '''\n```\n'''",
            "# %%time",
        ] {
            let source = format!("{header}```python\n{body}\n```");
            let positioned = super::matching::positioned_sources(
                &mut engine.converter,
                &source,
                &[(1, [header.lines().count() + 1, 0])],
                None,
            )?;
            let expected = engine.converter.convert(&source, None)?;
            assert_eq!(
                positioned.sources,
                [text(&expected["cells"][0]["source"])],
                "{source:?}"
            );
            let mut notebook = engine.converter.convert(
                &format!("{header}```python\nremoved = 1\n{body}\n```"),
                None,
            )?;
            notebook["cells"][0]["metadata"] = json!({"custom":"kept"});
            notebook["cells"][0]["outputs"] =
                json!([{"output_type":"stream","name":"stdout","text":"kept\n"}]);
            notebook["cells"][0]["execution_count"] = json!(7);
            let identity = notebook["cells"][0]["id"].clone();
            let merged = engine
                .converter
                .call(&json!({"op":"convert", "text":source, "existing":notebook,
            "identities":{"0":{"id":identity,"source":positioned.sources[0]}}}))?;
            for key in ["id", "metadata", "outputs", "execution_count"] {
                assert_eq!(merged["cells"][0][key], notebook["cells"][0][key]);
            }
            assert_eq!(merged["cells"][0]["source"], expected["cells"][0]["source"]);
        }
    }
    Ok(())
}

#[test]
fn save_outputs_preserve_identity_and_reject_ambiguous_or_stale_files() -> Result<()> {
    let mut positioned = save_engine()?;
    let source = "```python\n# 日本語\nprint(1)\n```\n\n```python\nprint(1)\n```";
    let positioned_sources = super::matching::positioned_sources(
        &mut positioned.converter,
        source,
        &[
            (3, [6, 0]),
            (2, [2, 0]),
            (4, [2, 0]),
            (2, [2, 0]),
            (1, [1, 2]),
        ],
        None,
    )?;
    assert_eq!(
        positioned_sources.sources,
        ["# 日本語\nprint(1)", "print(1)"]
    );
    assert_eq!(
        positioned_sources.positions,
        HashMap::from([(1, 0), (2, 0), (3, 1), (4, 0)])
    );
    let reversed = super::matching::positioned_sources(
        &mut positioned.converter,
        source,
        &[
            (1, [1, 2]),
            (2, [2, 0]),
            (4, [2, 0]),
            (3, [6, 0]),
            (2, [2, 0]),
        ],
        None,
    )?;
    assert_eq!(reversed.sources, positioned_sources.sources);
    assert_eq!(reversed.positions, positioned_sources.positions);
    let positioned_sources = super::matching::positioned_sources(
        &mut positioned.converter,
        &format!("{source}\n"),
        &[(5, [8, 0])],
        None,
    )?;
    assert_eq!(
        positioned_sources.sources,
        ["# 日本語\nprint(1)", "print(1)"]
    );
    assert!(positioned_sources.positions.is_empty());
    let positioned_sources = super::matching::positioned_sources(
        &mut positioned.converter,
        "```python\n```\n\n```python\nprint(2)\n```",
        &[(1, [1, 0]), (2, [4, 0])],
        None,
    )?;
    assert_eq!(positioned_sources.sources, ["", "print(2)"]);
    assert_eq!(
        positioned_sources.positions,
        HashMap::from([(1, 0), (2, 1)])
    );
    for starts in [vec![(1, [1, 3])], vec![(1, [99, 0])], vec![(1, [1, 99])]] {
        assert!(
            super::matching::positioned_sources(&mut positioned.converter, source, &starts, None)
                .is_err()
        );
    }
    assert!(
        super::matching::positioned_sources(
            &mut positioned.converter,
            source,
            &[(7, [2, 0]), (7, [6, 0])],
            None,
        )
        .unwrap_err()
        .to_string()
        .contains("Ambiguous notebook output position")
    );
    drop(positioned);
    for export in [false, true] {
        let directory = save_directory()?;
        let path = directory.path().join("duplicate.ipynb");
        let mut engine = save_engine()?;
        let (buffer, mtime) = save_duplicate_fixture(&mut engine, &path)?;
        let original = notebook::read_json(&path)?;
        if export {
            engine.export(&json!({"path":path,"buf":1,"overwrite":true,
            "lines":buffer.split('\n').collect::<Vec<_>>()}))?;
        } else {
            engine.write(&json!({"path":path,"buf":1,"text":buffer,"mtime":mtime}))?;
        }
        let saved = notebook::read_json(&path)?;
        assert_eq!(text(&saved["cells"][1]["outputs"][0]["text"]), "first\n");
        assert_eq!(text(&saved["cells"][2]["outputs"][0]["text"]), "new\n");
        assert_eq!(saved["cells"][1]["execution_count"], 1);
        assert_eq!(saved["cells"][2]["execution_count"], 3);
        for index in 0..3 {
            assert_eq!(saved["cells"][index]["id"], original["cells"][index]["id"]);
            assert_eq!(
                saved["cells"][index]["metadata"],
                original["cells"][index]["metadata"]
            );
        }
        assert_eq!(
            saved["cells"][0]["attachments"],
            original["cells"][0]["attachments"]
        );
        assert_eq!(saved["metadata"]["custom"], "keep");
    }
    for (language, fence, target) in ["python", "julia"].into_iter().flat_map(|language| {
        ["```", "````"]
            .into_iter()
            .flat_map(move |fence| (0..3).map(move |target| (language, fence, target)))
    }) {
        let directory = save_directory()?;
        let path = directory.path().join("emptied.ipynb");
        let mut engine = save_engine()?;
        let value = "value = \"日本語🙂\"";
        let bodies = (0..3)
            .map(|index| if index == target { value } else { "" })
            .collect::<Vec<_>>();
        let buffer = bodies
            .iter()
            .map(|source| format!("{fence}{language}\n{source}\n{fence}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut original = engine.converter.convert(&buffer, None)?;
        assert_eq!(
            original["cells"].as_array().unwrap().len(),
            3,
            "{language} {fence} target {target}"
        );
        original["metadata"]["jupytext"]["cell_metadata_filter"] = json!("-all");
        for (index, cell) in original["cells"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            cell["id"] = json!(format!("cell-{index}"));
            cell["metadata"] = json!({"private":index,"tags":[format!("tag-{index}")]});
            cell["execution_count"] = json!(index + 1);
            cell["outputs"] =
                json!([{"output_type":"stream","name":"stdout","text":format!("{index}\n")}]);
        }
        notebook::split_lines(&mut original);
        notebook::write_atomic(&path, &original, None)?;
        let spans: Vec<_> = bodies
            .iter()
            .enumerate()
            .map(|(index, source)| json!({"begin":[1+index*4,0],"end":[1+index*4,source.len()]}))
            .collect();
        engine.import(&json!({"buf":1,"path":path,"lines":buffer.split('\n').collect::<Vec<_>>(),"spans":spans}), false, false)?;
        let edited = buffer.replacen(&format!("{value}\n"), "", 1);
        for (index, cell) in engine.cells.iter_mut().enumerate() {
            let row = 1 + index * 4 - usize::from(index > target);
            cell.begin = [row, 0];
            cell.end = [row, 0];
            cell.source.clear();
        }
        for _ in 0..2 {
            engine.write(&json!({"buf":1,"path":path,"text":edited}))?;
            let saved = notebook::read_json(&path)?;
            for (index, cell) in saved["cells"].as_array().unwrap().iter().enumerate() {
                assert_eq!(text(&cell["source"]), "");
                for key in ["id", "metadata", "execution_count", "outputs"] {
                    assert_eq!(
                        cell[key], original["cells"][index][key],
                        "{language} {fence} target {target}, cell {index} {key}"
                    );
                }
            }
        }
    }
    {
        let mut engine = save_engine()?;
        let buffer =
            "```python\n\n```\n\n```python\nsecond = 2\n```\n\n```python\nfirst = 1 # live\n```";
        let mut notebook = engine.converter.convert(buffer, None)?;
        let originals = notebook["cells"].as_array().unwrap();
        assert_eq!(originals.len(), 3);
        let mut moved = vec![
            originals[2].clone(),
            originals[0].clone(),
            originals[1].clone(),
        ];
        moved[0]["source"] = json!("first = 1 # disk");
        moved[0]["metadata"] = json!({"custom":"keep"});
        notebook["cells"] = json!(moved);
        for (row, source, count) in [(1, "", 1), (5, "second = 2", 2), (9, "first = 1 # live", 3)] {
            let id = engine.new_cell(
                1,
                "python3".into(),
                [row, 0],
                [row, source.len()],
                source.into(),
            )?;
            let cell = engine.cells.iter_mut().find(|cell| cell.id == id).unwrap();
            cell.count = json!(count);
            cell.outputs = vec![
                json!({"output_type":"execute_result","execution_count":null,
            "data":{"text/plain":format!("{count}\n")},"metadata":{},"transient":{"display_id":"local"}}),
            ];
        }
        let normalized = json!({"python":{"":"","second = 2":"second = 2\n",
        "first = 1 # live":"first = 1\n","first = 1 # disk":"first = 1\n"}});
        let disk = notebook.clone();
        let positioned = positioned_for(&mut engine, 1, buffer)?;
        let comparison = engine
            .merge_outputs(&mut notebook, 1, None, &json!({}), Some(&positioned))
            .unwrap_err();
        assert!(comparison.downcast_ref::<SourceComparison>().is_some());
        assert_eq!(notebook, disk);
        assert!(engine.merge_outputs(&mut notebook, 1, None, &normalized, Some(&positioned))?);
        for (index, count) in [(0, 3), (1, 1), (2, 2)] {
            assert_eq!(notebook["cells"][index]["execution_count"], count);
            assert_eq!(
                notebook["cells"][index]["outputs"][0]["execution_count"],
                count
            );
            assert!(
                notebook["cells"][index]["outputs"][0]
                    .get("transient")
                    .is_none()
            );
        }
        assert_eq!(notebook["cells"][0]["metadata"]["custom"], "keep");
        let directory = save_directory()?;
        let path = directory.path().join("moved.ipynb");
        let mtime = notebook::write_atomic(&path, &disk, None)?;
        engine.write(
            &json!({"path":path,"buf":1,"text":buffer,"mtime":mtime,"normalized":normalized}),
        )?;
        let saved = notebook::read_json(&path)?;
        for (index, previous, count) in [(0, 1, 1), (1, 2, 2), (2, 0, 3)] {
            assert_eq!(saved["cells"][index]["id"], disk["cells"][previous]["id"]);
            assert_eq!(saved["cells"][index]["execution_count"], count);
        }
        assert_eq!(saved["cells"][2]["metadata"]["custom"], "keep");
    }
    {
        let mut engine = save_engine()?;
        engine.new_cell(1, "python3".into(), [4, 0], [4, 8], "print(1)".into())?;
        let mut notebook = json!({"cells":[
        {"cell_type":"code","source":"print(1)","outputs":[],"execution_count":1},
        {"cell_type":"code","source":"print(1)","outputs":[],"execution_count":2}]});
        let original = notebook.clone();
        let error = engine
            .merge_outputs(&mut notebook, 1, None, &json!({}), None)
            .unwrap_err();
        assert!(error.to_string().contains("Ambiguous"));
        assert_eq!(notebook, original);
        let buffer = "```python\nprint(1) # new\n```\n\n```python\nprint(1) # new\n```";
        engine.cells[0].begin = [5, 0];
        engine.cells[0].source = "print(1) # new".into();
        let normalized = json!({"python":{"print(1)":"print(1)\n","print(1) # new":"print(1)\n"}});
        let positioned = positioned_for(&mut engine, 1, buffer)?;
        let error = engine
            .merge_outputs(&mut notebook, 1, None, &normalized, Some(&positioned))
            .unwrap_err();
        assert!(error.to_string().contains("Ambiguous"));
        assert_eq!(notebook, original);
        let originals =
            json!({"cells":[{"id":"old","cell_type":"code","source":"print(1)","metadata":{}}]});
        let mut converted = json!({"cells":[
        {"id":"new-a","cell_type":"code","source":"print(1) # new","metadata":{}},
        {"id":"new-b","cell_type":"code","source":"print(1) # new","metadata":{}}]});
        let unchanged = converted.clone();
        let error = engine
            .preserve_cell_identity(&mut converted, &originals, 1, &normalized)
            .unwrap_err();
        assert!(error.to_string().contains("Ambiguous"));
        assert_eq!(converted, unchanged);
        engine.cells[0].begin = [0, 0];
        engine.cells[0].source = "print(1)".into();
        let mut prose_only = json!({"cells":[
        {"cell_type":"code","source":"print(1)","outputs":[],"execution_count":1}]});
        let unchanged = prose_only.clone();
        let positioned = positioned_for(&mut engine, 1, "print(1)")?;
        let error = engine
            .merge_outputs(&mut prose_only, 1, None, &json!({}), Some(&positioned))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("No notebook cell at output line")
        );
        assert_eq!(prose_only, unchanged);
    }
    {
        let mut engine = save_engine()?;
        let buffer =
            "print(1)\n\n```python\nprint(1)\n```\n\n```python\n\n```\n\n```python\nprint(1)\n```";
        let mut saved = engine.converter.convert(buffer, None)?;
        let code_cells: Vec<_> = saved["cells"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter(|cell| cell["cell_type"] == "code")
            .collect();
        assert_eq!(code_cells.len(), 3);
        for (index, cell) in code_cells.into_iter().enumerate() {
            cell["execution_count"] = json!(index + 1);
            cell["outputs"] =
                json!([{"output_type":"stream","name":"stdout","text":format!("{index}\n")}]);
        }
        let directory = save_directory()?;
        let path = directory.path().join("preview.ipynb");
        notebook::write_atomic(&path, &saved, None)?;
        let spans = json!([
        {"begin":[3,0],"end":[3,8]}, {"begin":[7,0],"end":[7,0]},
        {"begin":[11,0],"end":[11,8]}]);
        engine.import(&json!({"buf":1,"path":path,"lines":buffer.split('\n').collect::<Vec<_>>(),"spans":spans}), false, false)?;
        assert!(engine.kernels.is_empty());
        assert!(engine.attached.is_empty());
        assert_eq!(engine.cells.len(), 3);
        for (index, row) in [3, 7, 11].into_iter().enumerate() {
            assert_eq!(engine.cells[index].begin, [row, 0]);
            assert_eq!(engine.cells[index].count, index + 1);
            assert_eq!(
                text(&engine.cells[index].outputs[0]["text"]),
                format!("{index}\n")
            );
        }
        let mut edited = save_engine()?;
        let changed = buffer.replacen("```python\nprint(1)", "```python\nprint(2)", 1);
        edited.import(&json!({"buf":1,"path":path,"lines":changed.split('\n').collect::<Vec<_>>(),"spans":spans}), false, false)?;
        assert_eq!(edited.cells.len(), 2);
        assert_eq!(edited.cells[0].begin, [7, 0]);
        assert_eq!(edited.cells[1].begin, [11, 0]);
        assert_eq!(edited.cells[1].count, 3);
    }
    {
        let mut engine = save_engine()?;
        let buffer = "```python\nvalue = 1 # second\n```\n\n```python\nvalue = 1 # first\n```";
        let mut notebook = json!({"cells":[
        {"cell_type":"code","source":"value = 1 # first","outputs":[],"execution_count":1},
        {"cell_type":"code","source":"value = 1 # second","outputs":[],"execution_count":2}]});
        engine.new_cell(
            1,
            "python3".into(),
            [5, 0],
            [5, 17],
            "value = 1 # first".into(),
        )?;
        engine.cells[0].count = json!(9);
        let normalized = json!({"python":{"value = 1 # first":"value = 1\n",
        "value = 1 # second":"value = 1\n"}});
        let positioned = positioned_for(&mut engine, 1, buffer)?;
        assert!(engine.merge_outputs(&mut notebook, 1, None, &normalized, Some(&positioned))?);
        assert_eq!(notebook["cells"][0]["execution_count"], 9);
        assert_eq!(notebook["cells"][1]["execution_count"], 2);
    }
    #[cfg(unix)]
    for during_read in [true, false] {
        let directory = save_directory()?;
        let path = directory.path().join("race.ipynb");
        let script = directory.path().join("converter.sh");
        let original = json!({"nbformat":if during_read {3} else {4},"cells":[
            {"cell_type":"code","source":"print(1)","outputs":[],"execution_count":null}]});
        std::fs::write(&path, serde_json::to_vec(&original)?)?;
        std::fs::File::options()
            .write(true)
            .open(&path)?
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )?;
        let response = if during_read {
            "printf '%s\\n' '{\"ok\":true,\"result\":{\"notebook\":{\"nbformat\":4,\"cells\":[]}}}'\n".to_owned()
        } else {
            "printf '%s\\n' '{\"ok\":true,\"result\":{\"sources\":[\"print(1)\"],\"positions\":[[1,0]]}}'\n".to_owned()
        };
        let quoted_path = path.to_string_lossy().replace('\'', "'\\''");
        std::fs::write(
            &script,
            format!(
                "IFS= read -r request\nprintf '%s\\n' '{{\"external\":true}}' > '{quoted_path}'\n{response}"
            ),
        )?;
        let mut engine = Engine::new("sh".into(), &script)?;
        engine.attached.insert(1, vec!["python3".into()]);
        engine.new_cell(1, "python3".into(), [1, 0], [1, 8], "print(1)".into())?;
        engine.cells[0].outputs =
            vec![json!({"output_type":"stream","name":"stdout","text":"new\n"})];
        let error = engine
            .export(&json!({"path":path,"buf":1,"overwrite":true,
            "lines":["```python","print(1)","```"]}))
            .unwrap_err();
        assert!(error.to_string().contains("changed on disk"), "{error:#}");
        assert_eq!(std::fs::read_to_string(&path)?, "{\"external\":true}\n");
    }
    Ok(())
}
