// Nested to match prost's cross-package super:: paths.
pub mod lore {
    pub mod model {
        pub mod v1 {
            tonic::include_proto!("lore.model.v1");
        }
    }
    pub mod revision {
        pub mod v1 {
            tonic::include_proto!("lore.revision.v1");
        }
    }
    pub mod thin_client {
        pub mod v1 {
            tonic::include_proto!("lore.thin_client.v1");
        }
    }
}
