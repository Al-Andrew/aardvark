use std::{sync::mpsc, time::Duration};

use aardvark_scripting::{
    ApplicationSnapshot, DiagnosticKind, EntrySnapshot, HostRequest, Limits, Operation, Panel,
    PanelSnapshot, PromptResponse, Runtime, RuntimeEvent,
};
use pretty_assertions::assert_eq;

fn snapshot(generation: u64) -> ApplicationSnapshot {
    let panel = |location: &str| PanelSnapshot {
        generation,
        location: location.to_owned(),
        entries: vec![
            EntrySnapshot {
                name: "one.txt".to_owned(),
                kind: "file".to_owned(),
                selected: true,
            },
            EntrySnapshot {
                name: "folder".to_owned(),
                kind: "directory".to_owned(),
                selected: false,
            },
        ],
        cursor: Some(1),
    };
    ApplicationSnapshot {
        active: Panel::Left,
        left: panel("/left"),
        right: panel("/right"),
    }
}

#[test]
fn registers_commands_and_emits_host_owned_file_operations() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "copy",
            r#"
            aardvark.register_command("script.copy", function()
                local panel = aardvark.panel("left")
                assert(panel.location == "/left")
                assert(panel.entries[1].name == "one.txt")
                aardvark.start_operation("copy", "left", "right", {1})
            end)
            "#,
        )
        .unwrap();

    assert_eq!(runtime.commands().collect::<Vec<_>>(), vec!["script.copy"]);
    runtime.invoke("script.copy", snapshot(42)).unwrap();
    assert_eq!(
        runtime.tick(),
        vec![HostRequest::FileOperation {
            operation: Operation::Copy,
            source: Panel::Left,
            destination: Panel::Right,
            source_generation: 42,
            destination_generation: 42,
            entries: vec![1],
        }]
    );
    assert!(runtime.is_enabled("copy"));
}

#[test]
fn host_reviewed_modules_load_without_exposing_lua_package_loading() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .add_module(
            "selection",
            r#"
            return {
                first = function(panel)
                    return panel.cursor
                end
            }
            "#,
        )
        .unwrap();
    runtime
        .load(
            "module-user",
            r#"
            local selection = aardvark.module("selection")
            aardvark.register_command("script.module", function()
                local index = selection.first(aardvark.panel("left"))
                aardvark.start_operation("copy", "left", "right", {index})
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.module", snapshot(9)).unwrap();

    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::FileOperation {
            source_generation: 9,
            ..
        }]
    ));
}

#[test]
fn reports_prompts_and_progress_through_host_requests() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "ui",
            r#"
            aardvark.register_command("script.ui", function()
                local confirmed = aardvark.prompt("Replace destination?")
                aardvark.progress(confirmed and "Copying" or "Skipped", 2, 10)
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.ui", snapshot(1)).unwrap();
    let request = runtime.tick().pop().unwrap();
    let HostRequest::Prompt {
        id,
        task,
        script,
        message,
    } = request
    else {
        panic!("expected prompt");
    };
    assert_eq!(script, "ui");
    assert_eq!(message, "Replace destination?");
    assert!(runtime.has_pending_work());
    assert_eq!(task.get(), 1);
    assert!(runtime.respond_prompt(id, PromptResponse::Confirmed(true)));
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress {
            label,
            completed: 2,
            total: 10
        }] if label == "Copying"
    ));
    assert!(!runtime.respond_prompt(id, PromptResponse::Confirmed(false)));
}

#[test]
fn yielded_coroutines_are_resumed_without_blocking_a_tick() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "yielding",
            r#"
            aardvark.register_command("script.yield", function()
                aardvark.progress("first", 1, 2)
                aardvark.yield()
                aardvark.progress("second", 2, 2)
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.yield", snapshot(1)).unwrap();
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "first"
    ));
    assert!(runtime.has_pending_work());
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "second"
    ));
    assert!(!runtime.has_pending_work());
}

#[test]
fn cancellation_drops_a_coroutine_without_running_it() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "cancel",
            r#"
            aardvark.register_command("script.cancel", function()
                aardvark.progress("must not run", 1, 1)
            end)
            "#,
        )
        .unwrap();
    let task = runtime.invoke("script.cancel", snapshot(1)).unwrap();
    assert!(runtime.cancel(task));
    assert!(runtime.tick().is_empty());
    assert_eq!(
        runtime.take_diagnostics()[0].kind,
        DiagnosticKind::Cancelled
    );
    assert!(runtime.is_enabled("cancel"));
}

#[test]
fn runtime_errors_disable_only_the_offending_script() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "bad",
            r#"aardvark.register_command("script.bad", function() error("boom") end)"#,
        )
        .unwrap();
    runtime
        .load(
            "good",
            r#"
            aardvark.register_command("script.good", function()
                aardvark.progress("still alive", 1, 1)
            end)
            "#,
        )
        .unwrap();

    runtime.invoke("script.bad", snapshot(1)).unwrap();
    assert!(runtime.tick().is_empty());
    assert!(!runtime.is_enabled("bad"));
    assert!(runtime.is_enabled("good"));
    runtime.invoke("script.good", snapshot(1)).unwrap();
    assert_eq!(runtime.tick().len(), 1);
}

#[test]
fn instruction_exhaustion_disables_an_infinite_loop() {
    let limits = Limits {
        instructions_per_callback: 10_000,
        callback_time: Duration::from_secs(1),
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits);
    runtime
        .load(
            "loop",
            r#"aardvark.register_command("script.loop", function() while true do end end)"#,
        )
        .unwrap();
    runtime.invoke("script.loop", snapshot(1)).unwrap();

    assert!(runtime.tick().is_empty());
    assert!(!runtime.is_enabled("loop"));
    assert_eq!(
        runtime.take_diagnostics()[0].kind,
        DiagnosticKind::ResourceLimit
    );
}

#[test]
fn runaway_recursion_is_contained_as_a_script_failure() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "recursive",
            r#"
            aardvark.register_command("script.recursive", function()
                local function recurse()
                    recurse()
                end
                recurse()
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.recursive", snapshot(1)).unwrap();

    assert!(runtime.tick().is_empty());
    assert!(!runtime.is_enabled("recursive"));
    assert!(matches!(
        runtime.take_diagnostics()[0].kind,
        DiagnosticKind::Runtime | DiagnosticKind::ResourceLimit
    ));
}

#[test]
fn memory_exhaustion_disables_only_the_allocating_script() {
    let limits = Limits {
        memory_bytes: 1024 * 1024,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits);
    runtime
        .load(
            "memory",
            r#"
            aardvark.register_command("script.memory", function()
                local values = {}
                while true do
                    values[#values + 1] = string.rep("x", 16384)
                end
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.memory", snapshot(1)).unwrap();

    assert!(runtime.tick().is_empty());
    assert!(!runtime.is_enabled("memory"));
    assert_eq!(
        runtime.take_diagnostics()[0].kind,
        DiagnosticKind::ResourceLimit
    );
}

#[test]
fn unsafe_libraries_and_native_loading_are_absent() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "sandbox",
            r#"
            assert(io == nil)
            assert(os == nil)
            assert(debug == nil)
            assert(package == nil)
            assert(require == nil)
            assert(dofile == nil)
            assert(loadfile == nil)
            assert(load == nil)
            assert(collectgarbage == nil)
            assert(pcall == nil)
            assert(xpcall == nil)
            assert(tonumber == nil)
            assert(coroutine == nil)
            assert(string == nil)
            assert(math == nil)
            assert(table == nil)
            assert(utf8 == nil)
            assert(print == nil)
            assert(warn == nil)
            aardvark.register_command("script.sandbox", function() end)
            "#,
        )
        .unwrap();
}

#[test]
fn nested_coroutines_and_long_c_library_calls_are_not_exposed() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "bounded",
            r#"
            assert(coroutine == nil)
            assert(string == nil)
            assert(table == nil)
            assert(load == nil)
            aardvark.register_command("script.bounded", function()
                aardvark.progress("responsive", 1, 1)
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.bounded", snapshot(1)).unwrap();
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "responsive"
    ));
}

#[test]
fn forbidden_nested_coroutine_and_c_helpers_fail_within_host_timeout() {
    for (name, body) in [
        (
            "nested",
            "local thread = coroutine.create(function() while true do end end); \
             coroutine.resume(thread)",
        ),
        ("c-helper", "string.rep('x', 1000000000)"),
    ] {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut runtime = Runtime::new(Limits::default());
            runtime
                .load(
                    name,
                    &format!("aardvark.register_command('script.test', function() {body} end)"),
                )
                .unwrap();
            runtime.invoke("script.test", snapshot(1)).unwrap();
            runtime.tick();
            sender.send(!runtime.is_enabled(name)).unwrap();
        });

        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(250)),
            Ok(true),
            "{name} did not fail promptly"
        );
    }
}

#[test]
fn yielded_script_cannot_starve_another_ready_script() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "a",
            r#"
            aardvark.register_command("script.forever", function()
                while true do
                    aardvark.progress("a", 1, 1)
                    aardvark.yield()
                end
            end)
            "#,
        )
        .unwrap();
    runtime
        .load(
            "b",
            r#"
            aardvark.register_command("script.once", function()
                aardvark.progress("b", 1, 1)
            end)
            "#,
        )
        .unwrap();
    runtime.invoke("script.forever", snapshot(1)).unwrap();
    runtime.invoke("script.once", snapshot(1)).unwrap();

    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "a"
    ));
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "b"
    ));
}

#[test]
fn snapshot_and_request_limits_are_checked_before_queue_growth() {
    let limits = Limits {
        max_snapshot_entries: 1,
        max_requests_per_callback: 1,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits);
    runtime
        .load(
            "limited",
            r#"
            aardvark.register_command("script.limited", function()
                aardvark.progress("one", 1, 2)
                aardvark.progress("two", 2, 2)
            end)
            "#,
        )
        .unwrap();
    assert!(runtime.invoke("script.limited", snapshot(1)).is_err());
}

#[test]
fn queue_module_and_request_exhaustion_do_not_corrupt_other_scripts() {
    let limits = Limits {
        max_pending_callbacks: 1,
        max_requests_per_callback: 1,
        max_modules: 1,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits);
    runtime.add_module("one", "return { value = 1 }").unwrap();
    assert!(runtime.add_module("two", "return {}").is_err());
    runtime
        .load(
            "queue-overflow",
            r#"
            aardvark.on("event", function() end)
            aardvark.on("event", function() end)
            "#,
        )
        .unwrap();
    runtime
        .load(
            "request-overflow",
            r#"
            aardvark.register_command("script.overflow", function()
                aardvark.progress("one", 1, 2)
                aardvark.progress("two", 2, 2)
            end)
            "#,
        )
        .unwrap();
    runtime
        .load(
            "healthy",
            r#"
            local module = aardvark.module("one")
            aardvark.on("event", function()
                aardvark.progress("event", module.value, 1)
            end)
            aardvark.register_command("script.healthy", function()
                aardvark.progress("healthy", 1, 1)
            end)
            "#,
        )
        .unwrap();

    runtime.emit(RuntimeEvent::Named("event".to_owned()), snapshot(1));
    assert!(!runtime.is_enabled("queue-overflow"));
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "event"
    ));

    runtime.invoke("script.overflow", snapshot(1)).unwrap();
    assert!(runtime.tick().is_empty());
    assert!(!runtime.is_enabled("request-overflow"));

    runtime.invoke("script.healthy", snapshot(1)).unwrap();
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "healthy"
    ));
}

#[test]
fn event_callbacks_keep_registration_order_and_script_isolation() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "events",
            r#"
            aardvark.on("changed", function()
                aardvark.progress("first", 1, 2)
            end)
            aardvark.on("changed", function()
                aardvark.progress("second", 2, 2)
            end)
            "#,
        )
        .unwrap();
    runtime.emit(RuntimeEvent::Named("changed".to_owned()), snapshot(1));

    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "first"
    ));
    assert!(matches!(
        runtime.tick().as_slice(),
        [HostRequest::Progress { label, .. }] if label == "second"
    ));
}

#[test]
fn rejects_collisions_and_spoofed_or_stale_operation_inputs_are_bounded() {
    let mut runtime = Runtime::new(Limits::default());
    runtime
        .load(
            "first",
            r#"aardvark.register_command("script.same", function() end)"#,
        )
        .unwrap();
    assert!(
        runtime
            .load(
                "second",
                r#"aardvark.register_command("script.same", function() end)"#
            )
            .is_err()
    );

    let mut invalid = Runtime::new(Limits::default());
    invalid
        .load(
            "invalid",
            r#"
            aardvark.register_command("script.invalid", function()
                aardvark.start_operation("move", "left", "right", {999})
            end)
            "#,
        )
        .unwrap();
    invalid.invoke("script.invalid", snapshot(7)).unwrap();
    assert!(invalid.tick().is_empty());
    assert!(!invalid.is_enabled("invalid"));
}
