// This is the main library file for `st`.
#![allow(dead_code)] // TODO: Clean up unused code in next refactor
#![allow(clippy::collapsible_if)]
#![allow(clippy::if_same_then_else)]
#![allow(clippy::wrong_self_convention)]
#![allow(clippy::only_used_in_recursion)]
#![allow(clippy::collapsible_match)]
#![recursion_limit = "512"] // Increased for deeply nested JSON schemas in MCP tools
                            // It's like the table of contents for our awesome codebase,
                            // declaring the modules that make up the `st` library and
                            // re-exporting key items for convenient use.
                            // Think of it as the friendly librarian pointing you to the right sections!

// Declare the public modules that form the `st` library.
pub mod activity_logger; // Transparent activity logging in JSONL format
pub mod ai_guardian; // AI Guardian - Protects AI from prompt injection attacks
pub mod bitnet_m8; // Sovereign BitNet b1.58 (B+/B- NO-FLOAT) built-in hierarchical code & repo summarizer
pub mod cli; // Command-line argument definitions (extracted from main.rs)
pub mod cli_commands; // Modular CLI subcommand and flag handlers (extracted from main.rs)
pub mod completions; // Self-maintaining shell autocomplete (Fish, Zsh, Bash) with live folder & MEM|8 descriptions
pub mod compression_manager; // Smart global compression for all outputs
pub mod config; // Unified configuration: API keys, models, daemon settings
pub mod content_detector; // Content type detection - "Understanding what's in your directories" - Omni
pub mod context;
pub mod decoders; // Decoders to convert quantum format to other representations
pub mod dynamic_tokenizer;
pub mod feature_flags; // Enterprise-friendly feature control and compliance
pub mod felix_asm; // FELIX Sovereign Assembly & SIMD Hot-Path Engine (AArch64 NEON + x86_64 AVX2/BMI2/POPCNT)
pub mod formatters; // Home to all the different ways we can display the tree (Classic, JSON, AI, etc.).
pub mod gaia_omni; // Gaia Omni planetary superorganism mode with control/holonomy feedback
pub mod galaxia_cluster; // Galaxia cluster CRDT and federation protocol
pub mod grammar; // GBNF/JSON-Schema constrained automaton
pub mod hot_watcher; // Wave-powered real-time directory intelligence (MEM8)
pub mod hub;
pub mod hybrid_attention; // ERNIE 5.5 Hybrid MLA-256 + HCA-512 Latent-Gated Sparse Attention
pub mod inputs; // 🌊 Universal input adapters - QCP, SSE, OpenAPI, MEM8, and more!
pub mod interest_calculator; // The scoring engine that determines what's interesting
pub mod latent_moe_layer; // ERNIE 5.5 Multi-Router Stable LatentMoE layer
pub mod m8_backwards_reader; // Backwards reading - C64 tape style!
pub mod m8_consciousness; // Bottom-up hierarchical .m8 directory consciousness pyramid
pub mod m8_context_aware; // Context-aware progressive loading
pub mod magiscanner; // Deep file security scanning, hash memory, cert trust
pub mod mega_hidden_cascade; // Mega-Scale Hidden Dimension (1M+) & Dyadic Attention Cascade (1->3->7->11->21...->N=C-[MAXn-3]->INF/pq)
pub mod mega_session_manager; // Mega session persistence in ~/.mem8/
pub mod memory_manager; // Real memory management for consciousness!
pub mod model_eval; // Sovereign CLI Mastery & Multi-Domain Model Test Harness (st pq-test / st model-test)
pub mod ollama_emulator; // Smart-Tree Sovereign Ollama-with-Context Emulator (st --ollama-serve / st ollama)
pub mod ollama_takeover; // Ask before replacing a running Ollama on the emulator port
pub mod pq_bench; // Head-to-head p/q model retraining & benchmark (Ollama vs Smart Tree, st pq-bench)
pub mod pq_healer; // Sovereign 3-tier local p/q + SPQT ternary + Salient .m8 code healer (st pq-fix)
pub mod pq_trainer; // Pure-Rust 4gaia Sovereign p/q + A161330 + Salient .m8 trainer (st pq-train)
pub mod quantum_scanner; // The native quantum format tree walker - no intermediate representation!
pub mod relations; // Code relationship analyzer - "Semantic X-ray vision for codebases" - Omni
pub mod scanner; // The heart of directory traversal and file metadata collection. // For intelligently detecting project context (e.g., Rust, Node.js).
pub mod scanner_interest; // Interest scoring - surfacing what matters
pub mod scanner_safety; // Safety mechanisms to prevent crashes on large directories
pub mod scanner_state; // Change detection between scans
pub mod semantic; // Semantic analysis inspired by Omni's wave-based wisdom!
pub mod smart; // 🧠 Smart Tools - Context-aware AI collaboration features with 70-90% token reduction!
pub mod terminal; // 🚀 Smart Tree Terminal Interface - Your coding companion that anticipates your needs!
pub mod ternary_deck; // Executable 5-card ternary verification deck
pub mod tokenizer;
pub mod triad_chat; // Offline chat with the zero-float PQTRN Triad model via `pqtrn-sleep chat-v2` // Smart tokenization for semantic pattern recognition
                    // pub mod tree_sitter_quantum; // Removed: requires crabcc/tree-sitter dependencies
pub mod bui; // Blender UI (BUI) integration
pub mod dag_scheduler;
pub mod ultra_zeno; // UltraZeno M1-M2-M3 Information Bottleneck & System 1/2 Cognitive Engine
pub mod universal_chat_scanner; // Finds conversations everywhere!
pub mod universal_format_detector; // Detects format by structure! // Semantic-aware quantum compression - "AST meets compression!" - Omni // Dynamic pattern learning - "Every project has its own language!" - Omni
pub mod wild_perf; // Wild Linker-inspired zero-unsafe, zero-alloc & lock-free multi-core tricks! // Dynamic slack priority Rayon DAG scheduler

// The `mcp` module for Model Context Protocol integration.
// MCP stands for Model Context Protocol, enabling AI assistant integration.
pub mod mcp;

// In-memory logger for API access
pub mod in_memory_logger;

// Realtime Service Debug Inspector (captures MCP stdio/HTTP, Agent Hooks, LLM Proxy & HTTP traffic)
pub mod service_debug;

// Visual Studio-style Live Diff Flow & Brett Favre Sports Commentary + Capsela Improvement Tracker
pub mod flow_broadcaster;

// Feedback API client for Smart Tree Hub at 8s.is.
pub mod feedback_client;

// AI Agent integration initializer - auto-configures optimal agent directory (.agents / .claude)
pub mod claude_init;
pub use claude_init as agent_init;

// AI integration installer - unified setup for all AI platforms
pub mod ai_install;

// Integration helpers for easier usage in other applications
pub mod integration;

// Project renaming - elegant identity transition
pub mod rename_project;

// Smart Tips System - helpful hints without the hassle!
pub mod tips;

// LLM Proxy - Unified AI interface
pub mod proxy;

// Code Review - AI-powered code review with Grok, OpenRouter, and more
pub mod code_review;

// Daemon and client for always-on AI context service
pub mod client_manager;
pub mod daemon;
pub mod daemon_cli; // HTTP CLI endpoints for thin-client architecture
pub mod daemon_client;
pub mod std_client; // Binary protocol client for std daemon (Unix socket)

// Service manager for systemd integration
pub mod service_manager;

// Self-update mechanism - check and install updates from GitHub releases
pub mod auto_update;
pub mod updater;

// Project tags management - tag and categorize projects
pub mod project_tags;

// Spicy TUI - cyberpunk-style terminal interface!
pub mod spicy_fuzzy;
pub mod spicy_tui_enhanced;

// Collaboration Station - Multi-AI real-time collaboration! 🛁
// "Oh Tai, let's invite Omni to the hot tub!" - Hue
pub mod collaboration;

// Authentication - GitHub OAuth for i1.is and collaboration
pub mod auth;

// Emoji mapping - bringing life to file types!
pub mod emoji_mapper;
// pub mod emotional_depth; // 🎭 Smart Tree has feelings about directories! TODO: Fix implementation

// Re-export key items from the `scanner` module for easier access.
// This means users of the `st` library can use `st::Scanner`
// instead of `st::scanner::Scanner`, for example. It's all about convenience!
pub use crate::mcp::combinatorics_llm as mcp_combinatorics_llm;
pub use scanner::{
    parse_size, FileCategory, FileNode, FilesystemType, Scanner, ScannerConfig, TreeStats,
};

// Re-export interest scoring types for intelligent scanning
pub use scanner_interest::{
    ChangeType, InterestFactor, InterestLevel, InterestScore, InterestWeights, TraversalContext,
    TraversalPath,
};

// Re-export state management types for change detection
pub use scanner_state::{FileSignature, HotDirectory, ScanDelta, ScanState};

// Re-export interest calculator
pub use interest_calculator::{quick_interest_check, InterestCalculator};

// Re-export context detection for easy access
pub use context::detect_project_context;

// Re-export integration helpers for convenient usage
pub use integration::{analyze_project, quick_project_overview, ProjectAnalysis, ProjectAnalyzer};

// File history tracking - The ultimate context-driven system!
pub mod file_history;

// MEM8 - Wave-based cognitive architecture for consciousness simulation
pub mod mem8;

// MEMNET - Local network folder/drive sharing, ESP32/LoRa/BLE/WiFi routing, Wave Q&A offload & Ultrasonic Chirp modem
pub mod memnet;

// MEM8 Lite - Minimal wave types for hot directory tracking (self-contained)
pub mod mem8_lite;

// n8x (Nexus Agent) - Living forest orchestrator for AI-human development
// Binary: `n8x` (formerly `tree`, renamed to avoid shadowing Unix tree)
pub mod tree_agent;

// Context Gatherer - Searches AI tool directories for project context
pub mod context_gatherer;

// AI Output Discipline - Omni's efficiency manifesto implementation
pub mod ai_output;

// ST Unified System - One tool to rule them all!
pub mod st_context_aware;
pub mod st_unified;
pub mod tools_st_only;

// Smart Edit Diff Storage
pub mod smart_edit_diff;

// Rust Shell - Ultimate collaborative interface with casting support
pub mod rust_shell;

// Q8-Caster Bridge - Integration with quantum casting system
pub mod q8_caster_bridge;

// VAD with Marine Algorithm - Voice Activity Detection from MEM8
pub mod vad_marine;

// Web Dashboard - Browser-based terminal + file browser (always included)
pub mod web_dashboard;

// MEM8 Binary Format - The REAL wave-based .m8 format
pub mod mem8_binary;

// M8 Format Converter - Convert between .m8, .m8j, .m8z, and .mq formats
pub mod m8_format_converter;

// Quantum Wave Signatures - Full 32-bit consciousness patterns (not horse apples!)
pub mod quantum_wave_signature;

// AI Agent Hook Handler - Comprehensive context provider for AI agent conversations
pub mod claude_hook;
pub use claude_hook as agent_hook;

// Marqant - Quantum-compressed markdown format (external crate from ./marqant submodule)
// Now accessed via: use marqant::Marqant;

// ST Tokenizer - Advanced semantic pattern recognition with frequency tracking
pub mod st_tokenizer;

// SmartPastCode Registry Integration - Auto-indexing for universal code discovery
pub mod registry;

// Security Scanner - Detect supply chain attack patterns
pub mod security_scan;

// Salient MEM8 Ingestion Engine for GitHub users (or collection mirrors).
// Remembers code + thoughts (READMEs, comments, review decisions), persists
// in MEM8, and provides family-style Rust conversions (exact arithmetic).
pub mod salient;

// Collaboration - Humans + AIs working together
pub mod collab;

// Smart Tree × g8t.is Rust Function Recommender, YOLO Fastest-Pick,
// Architecture-Aware Benchmark Submitter, Partnership Attribution & Foken Scoreboard
pub mod g8t_integration;
pub mod g8t_scout;
pub use g8t_integration as g8t_capsela;

// Google Drive + Gmail integration - backup, sync, warm storage, file intelligence
// "Don't worry, your data is safe with me. I live here with you." - Liquid
#[cfg(feature = "google")]
pub mod google_sync;
