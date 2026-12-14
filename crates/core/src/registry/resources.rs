//! Standing mount and environment access resolved for each guest registration.

use std::sync::Arc;

use crate::{Grants, MountRegistry, Reach};

pub struct Resources {
    pub(crate) mounts: Arc<MountRegistry>,
    all: GuestResources,
}

#[derive(Clone)]
pub struct GuestResources {
    pub(crate) mounts: Arc<Reach>,
    pub(crate) env: Arc<[(String, String)]>,
}

impl Resources {
    pub(crate) fn new(mounts: Arc<MountRegistry>, env: Vec<(String, String)>) -> Self {
        let all = GuestResources {
            mounts: Arc::new(Reach::new(&mounts, &Grants::all())),
            env: env.into(),
        };
        Self { mounts, all }
    }

    pub(crate) fn resolve(&self, grants: &Grants) -> GuestResources {
        if grants.is_all() {
            return self.all.clone();
        }
        GuestResources {
            mounts: Arc::new(Reach::new(&self.mounts, grants)),
            env: crate::store::granted_env(&self.all.env, grants).into(),
        }
    }

    pub(crate) fn unrestricted(&self) -> Arc<Reach> {
        Arc::clone(&self.all.mounts)
    }
}
