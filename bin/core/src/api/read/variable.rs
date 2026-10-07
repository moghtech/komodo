use database::mongo_indexed::doc;
use database::mungos::mongodb::options::FindOptions;
use komodo_client::api::read::*;
use mogh_resolver::Resolve;

use crate::{
  helpers::query::{get_variable, list_variables},
  sync::variables::mask_variable_value,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetVariable {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetVariableResponse> {
    let mut variable = get_variable(&self.name).await?;
    if !variable.is_secret || user.admin {
      return Ok(variable);
    }
    variable.value = mask_variable_value(&variable.value);
    Ok(variable)
  }
}

impl Resolve<ReadArgs> for ListVariables {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListVariablesResponse> {
    let variables = list_variables(
      FindOptions::builder().sort(doc! { "name": 1 }).build(),
    )
    .await?;
    if user.admin {
      return Ok(variables);
    }
    let variables = variables
      .into_iter()
      .map(|mut variable| {
        if variable.is_secret {
          variable.value = mask_variable_value(&variable.value);
        }
        variable
      })
      .collect();
    Ok(variables)
  }
}
