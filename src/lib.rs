//! Native Rust implementation of the Cozmo wire protocol and UDP client.
//!
//! Units match the robot: millimetres, seconds and radians.
#![doc = include_str!("../README.md")]
pub mod activity;
pub mod anim;
pub mod anim_audio;
pub mod anim_controller;
pub mod audio;
pub mod audiokinetic;
pub mod behavior;
pub mod brain;
pub mod camera;
pub mod capture;
pub mod client;
pub mod companion;
pub mod config;
pub mod connection;
pub mod cube_lights;
pub mod edges;
pub mod emotions;
pub mod error;
pub mod event;
pub mod face_registry;
pub mod filter;
pub mod firmware;
pub mod flatbuffer;
pub mod frame;
pub mod freeplay_engine;
pub mod image;
pub mod lights;
pub mod markers;
pub mod mcp_server;
pub mod needs;
pub mod procedural_face;
pub mod protocol;
pub mod resources;
pub mod robot;
pub mod robot_debug;
pub mod run;
pub mod sensors;
pub mod util;
pub mod viewer;
pub mod vision;
pub mod window;

pub use client::Client;
pub use error::{Error, Result};
pub use frame::{Frame, FrameType};
pub use protocol::{Message, Packet};

// Dependencies whose types appear in the public API.
/// The `image` crate (`image` itself is a module of this crate).
pub use ::image as image_crate;
pub use rand;
pub use serde_json;
