//! The device API's schema, dumped from the dish's own reflection service.

use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, SerializeOptions};
use serde_json::Value;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Schema {
    request: MessageDescriptor,
    response: MessageDescriptor,
}

impl Schema {
    pub fn bundled() -> Self {
        Self::parse(include_bytes!("../../../assets/dish.protoset"))
            .expect("the bundled protoset holds the device schema")
    }

    pub fn parse(protoset: &[u8]) -> Result<Self, Error> {
        let pool = DescriptorPool::decode(protoset)?;
        let message = |name: &str| {
            pool.get_message_by_name(name)
                .ok_or(format!("{name} is missing"))
        };
        Ok(Self {
            request: message("SpaceX.API.Device.Request")?,
            response: message("SpaceX.API.Device.Response")?,
        })
    }

    pub fn encode_request(&self, json: &Value) -> Result<Vec<u8>, Error> {
        Ok(DynamicMessage::deserialize(self.request.clone(), json)?.encode_to_vec())
    }

    /// A `Device.Response` as proto3 JSON.
    pub fn decode_response(&self, bytes: &[u8]) -> Result<Value, Error> {
        let message = DynamicMessage::decode(self.response.clone(), bytes)?;
        let options = SerializeOptions::new();
        Ok(message.serialize_with_options(serde_json::value::Serializer, &options)?)
    }
}
