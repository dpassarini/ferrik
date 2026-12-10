//! Gate 2 end-to-end tests: scaffold, model, controller, db migrate/rollback,
//! inspect, check, and auto-generated CRUD tests across HTML, JSON, `.ai`, and 422.

use ferrik_cli::cli::{
    Cli, Commands, ControllerGenArgs, DatabaseDriver, DbArgs, DbCommand, GenerateArgs,
    GenerateCommand, ModelGenArgs, NewArgs, ProjectPathArgs, RollbackArgs, ScaffoldGenArgs,
    TestArgs,
};
use ferrik_cli::commands::check::{check_route_consistency, parse_cargo_json_diagnostics};
use ferrik_cli::commands::inspect::inspect_project;
use tempfile::tempdir;

#[test]
fn scaffold_model_controller_db_check_and_test_end_to_end() {
    let dir = tempdir().unwrap();

    // 1. Create fresh Ferrik app
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::New(NewArgs {
            app_name: "blog_app".to_string(),
            db: DatabaseDriver::Sqlite,
            ferrik_path: None,
            css: ferrik_cli::cli::CssFramework::Tailwind,
            skip_tailwind: false,
            path: Some(dir.path().to_path_buf()),
        }),
    })
    .expect("ferrik new failed");

    let app_dir = dir.path().join("blog_app");

    // 2. Generate full-stack scaffold: Post (including datetime field for UTC form round-trip)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Scaffold(ScaffoldGenArgs {
                name: "Post".to_string(),
                fields: vec![
                    "title:string".into(),
                    "body:text".into(),
                    "views:int".into(),
                    "published:bool".into(),
                    "published_at:datetime".into(),
                ],
                protected: false,
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate scaffold Post failed");

    // 3. Generate standalone model: Tag, then re-run with --force to verify no duplicate migration
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Model(ModelGenArgs {
                name: "Tag".to_string(),
                fields: vec!["name:string".into()],
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate model Tag failed");

    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Model(ModelGenArgs {
                name: "Tag".to_string(),
                fields: vec!["name:string".into(), "slug:string".into()],
                skip_tests: false,
                force: true,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate model Tag --force failed");

    let migration_files: Vec<_> = std::fs::read_dir(app_dir.join("migration/src"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with('m') && n.contains("_create_"))
        })
        .collect();
    assert_eq!(
        migration_files.len(),
        2,
        "Expected exactly 2 create migrations (posts + tags), found {:?}",
        migration_files
    );

    // 4. Generate standalone controller: Pages (including action named `create` to test non-collision)
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Controller(ControllerGenArgs {
                name: "Pages".to_string(),
                actions: vec!["about".into(), "pricing".into(), "create".into()],
                protected: false,
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate controller Pages failed");

    // 4b. Generate a `--protected` scaffold (Note) and `--protected` controller (Admin)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Scaffold(ScaffoldGenArgs {
                name: "Note".to_string(),
                fields: vec!["title:string".into(), "body:text".into()],
                protected: true,
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate scaffold Note --protected failed");

    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Controller(ControllerGenArgs {
                name: "Admin".to_string(),
                actions: vec!["dashboard".into()],
                protected: true,
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik generate controller Admin --protected failed");

    // Conflicting scaffold over existing `posts` or controller over scaffolded `posts` must fail without --force
    assert!(ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Controller(ControllerGenArgs {
                name: "posts".to_string(),
                actions: vec!["index".into()],
                protected: false,
                skip_tests: true,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .is_err());

    // 5. Inspect project metadata
    let report = inspect_project(&app_dir).expect("inspect failed");
    assert_eq!(report.manifest.models.len(), 3);
    assert_eq!(report.schema.tables.len(), 3);
    assert!(report
        .manifest
        .mcp_tools
        .iter()
        .any(|t| t.name == "create_post"));
    assert!(check_route_consistency(&app_dir).unwrap().is_empty());

    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Inspect(ProjectPathArgs {
            project_dir: Some(app_dir.clone()),
        }),
    })
    .unwrap();
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Inspect(ProjectPathArgs {
            project_dir: Some(app_dir.clone()),
        }),
    })
    .unwrap();

    // Share target dir to keep repeated test runs fast
    let shared_target =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/e2e-generated");
    std::env::set_var("CARGO_TARGET_DIR", &shared_target);

    // 6. Run db migrate -> rollback -> migrate
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Db(DbArgs {
            action: DbCommand::Migrate(ProjectPathArgs {
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik db migrate failed");

    assert!(app_dir.join("storage/development.sqlite3").exists());

    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Db(DbArgs {
            action: DbCommand::Rollback(RollbackArgs {
                steps: 1,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("ferrik db rollback failed");

    let after_rollback = inspect_project(&app_dir).expect("inspect after rollback failed");
    assert_eq!(after_rollback.schema.tables.len(), 2);

    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Db(DbArgs {
            action: DbCommand::Migrate(ProjectPathArgs {
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("second ferrik db migrate failed");

    // 7. Run ferrik check --json (compiles Askama templates + checks routes)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Check(ProjectPathArgs {
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("ferrik check failed");

    // 8. Run ferrik test --json (runs home, scaffold CRUD, model, and controller tests!)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Test(TestArgs {
            coverage: false,
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("ferrik test failed inside scaffolded project");
}

#[test]
fn parses_cargo_json_compiler_diagnostics() {
    let sample = r#"{"reason":"compiler-message","message":{"level":"error","message":"cannot find value `x`","spans":[{"file_name":"src/main.rs","line_start":12}]}}
{"reason":"compiler-artifact","target":{"name":"app"}}"#;
    let diags = parse_cargo_json_diagnostics(sample);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].level, "error");
    assert_eq!(diags[0].file.as_deref(), Some("src/main.rs"));
    assert_eq!(diags[0].line, Some(12));
}
