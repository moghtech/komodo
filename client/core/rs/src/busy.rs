use crate::entities::{
  action::ActionActionState, build::BuildActionState,
  deployment::DeploymentActionState, procedure::ProcedureActionState,
  repo::RepoActionState, server::ServerActionState,
  stack::StackActionState, swarm::SwarmActionState,
  sync::ResourceSyncActionState,
};

/// Whether an execution is in progress on the resource. While
/// it is, `ActionState::update` refuses to start another one.
///
/// Every flag / counter of an action state marks an execution in
/// progress, so every one of them must make it busy: an execution
/// let through alongside another one also resets the other's flag
/// when its guard drops (see the test below).
pub trait Busy {
  fn busy(&self) -> bool;
}

impl Busy for SwarmActionState {
  fn busy(&self) -> bool {
    false
  }
}

impl Busy for ServerActionState {
  fn busy(&self) -> bool {
    self.pruning_containers
      || self.pruning_images
      || self.pruning_networks
      || self.pruning_volumes
      || self.pruning_builders
      || self.pruning_buildx
      || self.pruning_system
      || self.starting_containers > 0
      || self.restarting_containers > 0
      || self.pausing_containers > 0
      || self.unpausing_containers > 0
      || self.stopping_containers > 0
      || self.destroying_containers > 0
  }
}

impl Busy for DeploymentActionState {
  fn busy(&self) -> bool {
    self.pulling
      || self.deploying
      || self.updating
      || self.starting
      || self.restarting
      || self.pausing
      || self.unpausing
      || self.stopping
      || self.destroying
      || self.renaming
  }
}

impl Busy for StackActionState {
  /// `running_services` is left out on purpose,
  /// see [StackActionState::running_services].
  fn busy(&self) -> bool {
    self.pulling
      || self.deploying
      || self.starting
      || self.restarting
      || self.pausing
      || self.unpausing
      || self.stopping
      || self.destroying
  }
}

impl Busy for BuildActionState {
  fn busy(&self) -> bool {
    self.building
  }
}

impl Busy for RepoActionState {
  fn busy(&self) -> bool {
    self.cloning || self.pulling || self.building || self.renaming
  }
}

impl Busy for ProcedureActionState {
  fn busy(&self) -> bool {
    self.running
  }
}

impl Busy for ActionActionState {
  fn busy(&self) -> bool {
    self.running > 0
  }
}

impl Busy for ResourceSyncActionState {
  fn busy(&self) -> bool {
    self.syncing
  }
}

#[cfg(test)]
mod tests {
  use serde::{Serialize, de::DeserializeOwned};
  use serde_json::Value;

  use super::*;

  /// Sets each field of the action state on its own (`true`, or `1`
  /// for a counter), and checks it makes the state busy, but for the
  /// `not_busy` ones, which must not. Reads the fields off the
  /// serialized state, so a field added later is checked too.
  fn assert_every_field_busy<
    S: Busy + Default + Serialize + DeserializeOwned,
  >(
    name: &str,
    not_busy: &[&str],
  ) {
    assert!(!S::default().busy(), "{name}: default state is busy");
    let Value::Object(fields) =
      serde_json::to_value(S::default()).unwrap()
    else {
      panic!("{name}: not serialized as an object");
    };
    for (field, value) in &fields {
      let set = match value {
        Value::Bool(_) => Value::Bool(true),
        Value::Number(_) => Value::from(1),
        other => panic!("{name}.{field}: unexpected value {other}"),
      };
      let mut state = fields.clone();
      state.insert(field.clone(), set);
      let state: S =
        serde_json::from_value(Value::Object(state)).unwrap();
      if not_busy.contains(&field.as_str()) {
        assert!(!state.busy(), "{name}.{field} makes it busy");
      } else {
        assert!(state.busy(), "{name}.{field} doesn't make it busy");
      }
    }
  }

  #[test]
  fn every_action_state_field_makes_busy() {
    assert_every_field_busy::<SwarmActionState>("Swarm", &[]);
    assert_every_field_busy::<ServerActionState>("Server", &[]);
    assert_every_field_busy::<DeploymentActionState>(
      "Deployment",
      &[],
    );
    // A RunStackService leaves the Stack free for Stop / Destroy.
    assert_every_field_busy::<StackActionState>(
      "Stack",
      &["running_services"],
    );
    assert_every_field_busy::<BuildActionState>("Build", &[]);
    assert_every_field_busy::<RepoActionState>("Repo", &[]);
    assert_every_field_busy::<ProcedureActionState>("Procedure", &[]);
    assert_every_field_busy::<ActionActionState>("Action", &[]);
    assert_every_field_busy::<ResourceSyncActionState>(
      "ResourceSync",
      &[],
    );
  }
}
