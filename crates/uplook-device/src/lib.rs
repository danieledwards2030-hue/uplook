//! Protobuf schema and gRPC-web client for the dish and the router.

mod client;
pub mod grpc_web;
mod schema;

pub use client::{DISH_HANDLE_URL, DeviceClient, DeviceError, ROUTER_HANDLE_URL};
pub use grpc_web::GrpcWebError;
pub use schema::Schema;
