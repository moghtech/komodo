use std::time::Duration;

use anyhow::{Context, anyhow};
use aws_config::{BehaviorVersion, Region};
use aws_sdk_ec2::{
  Client,
  types::{
    BlockDeviceMapping, EbsBlockDevice, Instance,
    InstanceNetworkInterfaceSpecification, InstanceStateChange,
    InstanceStateName, InstanceStatus, InstanceType, ResourceType,
    Tag, TagSpecification,
  },
};
use data_encoding::BASE64_NOPAD;
use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, SeverityLevel},
  builder::AwsBuilderConfig,
  komodo_timestamp,
};

use crate::{alert::send_alerts, config::core_config};

const POLL_RATE_SECS: u64 = 2;
const MAX_POLL_TRIES: usize = 30;

pub struct Ec2Instance {
  pub instance_id: String,
  pub ip: String,
}

/// Provides credentials in the core config file to the AWS client
#[derive(Debug)]
struct CredentialsFromConfig;

impl aws_credential_types::provider::ProvideCredentials
  for CredentialsFromConfig
{
  fn provide_credentials<'a>(
    &'a self,
  ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
  where
    Self: 'a,
  {
    aws_credential_types::provider::future::ProvideCredentials::new(
      async {
        let config = core_config();
        Ok(aws_credential_types::Credentials::new(
          &config.aws.access_key_id,
          &config.aws.secret_access_key,
          None,
          None,
          "komodo-config",
        ))
      },
    )
  }
}

async fn create_ec2_client(region: String) -> Client {
  let region = Region::new(region);
  let config = aws_config::defaults(BehaviorVersion::latest())
    .region(region)
    .credentials_provider(CredentialsFromConfig)
    .load()
    .await;
  Client::new(&config)
}

#[instrument("LaunchEc2Instance", skip(config))]
pub async fn launch_ec2_instance(
  name: &str,
  config: &AwsBuilderConfig,
) -> anyhow::Result<Ec2Instance> {
  let AwsBuilderConfig {
    region,
    instance_type,
    volume_gb,
    ami_id,
    subnet_id,
    security_group_ids,
    key_pair_name,
    assign_public_ip,
    use_public_ip,
    user_data,
    periphery_public_key: _,
    insecure_tls: _,
    port: _,
    use_https: _,
    git_providers: _,
    image_registries: _,
    secrets: _,
  } = config;
  let instance_type = handle_unknown_instance_type(
    InstanceType::from(instance_type.as_str()),
  )?;
  let client = create_ec2_client(region.clone()).await;
  let req = client
    .run_instances()
    .image_id(ami_id)
    .instance_type(instance_type)
    .network_interfaces(
      InstanceNetworkInterfaceSpecification::builder()
        .subnet_id(subnet_id)
        .associate_public_ip_address(*assign_public_ip)
        .set_groups(security_group_ids.to_vec().into())
        .device_index(0)
        .build(),
    )
    .key_name(key_pair_name)
    .tag_specifications(
      TagSpecification::builder()
        .tags(Tag::builder().key("Name").value(name).build())
        .resource_type(ResourceType::Instance)
        .build(),
    )
    .block_device_mappings(
      BlockDeviceMapping::builder()
        .set_device_name("/dev/sda1".to_string().into())
        .set_ebs(
          EbsBlockDevice::builder()
            .volume_size(*volume_gb)
            .build()
            .into(),
        )
        .build(),
    )
    .min_count(1)
    .max_count(1)
    .user_data(BASE64_NOPAD.encode(user_data.as_bytes()));

  let res = req
    .send()
    .await
    .context("failed to start builder ec2 instance")?;

  let instance = res
    .instances()
    .first()
    .context("instances array is empty")?;

  let instance_id = instance
    .instance_id()
    .context("instance does not have instance_id")?
    .to_string();

  let ip = terminate_on_err(
    &instance_id,
    wait_for_instance_ip(
      &client,
      instance,
      &instance_id,
      *use_public_ip,
    ),
    |instance_id| {
      spawn_terminate_ec2_instance(region.clone(), instance_id)
    },
  )
  .await?;

  Ok(Ec2Instance { instance_id, ip })
}

/// Polls the launched instance until it is running,
/// and returns the ip Core should reach Periphery on.
async fn wait_for_instance_ip(
  client: &Client,
  instance: &Instance,
  instance_id: &str,
  use_public_ip: bool,
) -> anyhow::Result<String> {
  for _ in 0..MAX_POLL_TRIES {
    let state_name =
      get_ec2_instance_state_name(client, instance_id).await?;
    if state_name == Some(InstanceStateName::Running) {
      let ip = if use_public_ip {
        get_ec2_instance_public_ip(client, instance_id).await?
      } else {
        instance
          .private_ip_address()
          .ok_or(anyhow!("instance does not have private ip"))?
          .to_string()
      };
      return Ok(ip);
    }
    tokio::time::sleep(Duration::from_secs(POLL_RATE_SECS)).await;
  }
  Err(anyhow!("instance not running after polling"))
}

/// Runs the steps which follow a successful launch. The instance
/// exists (and bills) from the moment RunInstances answered, and an
/// Err returned from here drops its id before the caller's build
/// cleanup could see it, so on Err the instance is handed to
/// `terminate` here, in one place, before the error is returned.
pub async fn terminate_on_err<T>(
  instance_id: &str,
  steps: impl Future<Output = anyhow::Result<T>>,
  terminate: impl FnOnce(String),
) -> anyhow::Result<T> {
  match steps.await {
    Ok(res) => Ok(res),
    Err(e) => {
      terminate(instance_id.to_string());
      Err(e.context(format!(
        "Termination queued for builder instance {instance_id}"
      )))
    }
  }
}

/// Terminates the instance in the background (with retries, and a
/// Critical alert when every retry failed), so the build doesn't
/// wait out the retry window.
pub fn spawn_terminate_ec2_instance(
  region: String,
  instance_id: String,
) {
  tokio::spawn(async move {
    let _ =
      terminate_ec2_instance_with_retry(region, &instance_id).await;
  });
}

const MAX_TERMINATION_TRIES: usize = 5;
const TERMINATION_WAIT_SECS: u64 = 15;

#[instrument("TerminateEc2Instance")]
pub async fn terminate_ec2_instance_with_retry(
  region: String,
  instance_id: &str,
) -> anyhow::Result<InstanceStateChange> {
  let client = create_ec2_client(region).await;
  for i in 0..MAX_TERMINATION_TRIES {
    match terminate_ec2_instance_inner(&client, instance_id).await {
      Ok(res) => {
        info!("instance {instance_id} successfully terminated.");
        return Ok(res);
      }
      Err(e) => {
        if i == MAX_TERMINATION_TRIES - 1 {
          error!("failed to terminate aws instance {instance_id}.");
          let alert = Alert {
            id: Default::default(),
            ts: komodo_timestamp(),
            resolved: false,
            level: SeverityLevel::Critical,
            target: ResourceTarget::system(),
            data: AlertData::AwsBuilderTerminationFailed {
              instance_id: instance_id.to_string(),
              message: format!("{e:#}"),
            },
            resolved_ts: None,
          };
          // Persist as an open alert so it is visible in the UI
          // and can be closed once the instance is handled.
          if let Err(e) =
            crate::state::db_client().alerts.insert_one(&alert).await
          {
            error!(
              "Failed to persist AwsBuilderTerminationFailed alert | {e:#}"
            );
          }
          send_alerts(&[alert]).await;
          return Err(e);
        }
        tokio::time::sleep(Duration::from_secs(
          TERMINATION_WAIT_SECS,
        ))
        .await;
      }
    }
  }
  unreachable!()
}

#[instrument("TerminateEc2InstanceInner", skip_all)]
async fn terminate_ec2_instance_inner(
  client: &Client,
  instance_id: &str,
) -> anyhow::Result<InstanceStateChange> {
  let res = client
    .terminate_instances()
    .instance_ids(instance_id)
    .send()
    .await
    .context("failed to terminate instance from aws")?
    .terminating_instances()
    .first()
    .context("terminating instances is empty")?
    .to_owned();
  Ok(res)
}

/// Automatically retries 5 times, waiting 2 sec in between
async fn get_ec2_instance_status(
  client: &Client,
  instance_id: &str,
) -> anyhow::Result<Option<InstanceStatus>> {
  let mut try_count = 1;
  loop {
    match async {
      anyhow::Ok(
        client
          .describe_instance_status()
          .instance_ids(instance_id)
          .send()
          .await
          .context("failed to describe instance status from aws")?
          .instance_statuses()
          .first()
          .cloned(),
      )
    }
    .await
    {
      Ok(res) => return Ok(res),
      Err(e) if try_count > 4 => return Err(e),
      Err(_) => {
        tokio::time::sleep(Duration::from_secs(2)).await;
        try_count += 1;
      }
    }
  }
}

async fn get_ec2_instance_state_name(
  client: &Client,
  instance_id: &str,
) -> anyhow::Result<Option<InstanceStateName>> {
  let status = get_ec2_instance_status(client, instance_id).await?;
  if status.is_none() {
    return Ok(None);
  }
  let state = status
    .unwrap()
    .instance_state()
    .ok_or(anyhow!("instance state is None"))?
    .name()
    .ok_or(anyhow!("instance state name is None"))?
    .to_owned();
  Ok(Some(state))
}

/// Automatically retries 5 times, waiting 2 sec in between
async fn get_ec2_instance_public_ip(
  client: &Client,
  instance_id: &str,
) -> anyhow::Result<String> {
  let mut try_count = 1;
  loop {
    match async {
      anyhow::Ok(
        client
          .describe_instances()
          .instance_ids(instance_id)
          .send()
          .await
          .context("failed to describe instances from aws")?
          .reservations()
          .first()
          .context("instance reservations is empty")?
          .instances()
          .first()
          .context("instances is empty")?
          .public_ip_address()
          .context("instance has no public ip")?
          .to_string(),
      )
    }
    .await
    {
      Ok(res) => return Ok(res),
      Err(e) if try_count > 4 => return Err(e),
      Err(_) => {
        tokio::time::sleep(Duration::from_secs(2)).await;
        try_count += 1;
      }
    }
  }
}

fn handle_unknown_instance_type(
  instance_type: InstanceType,
) -> anyhow::Result<InstanceType> {
  // `InstanceType::from` maps any unrecognized string to the
  // `Unknown` variant, which `values()` does not include.
  // This accepts every instance type the SDK knows about without
  // an allowlist which goes stale as AWS adds new families.
  if InstanceType::values().contains(&instance_type.as_str()) {
    Ok(instance_type)
  } else {
    Err(anyhow!("unknown InstanceType: {instance_type:?}"))
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex;

  use super::*;

  #[tokio::test]
  async fn a_failed_step_after_launch_terminates_the_instance() {
    let terminated = Mutex::new(Vec::new());
    let res = terminate_on_err(
      "i-0abc",
      async {
        anyhow::Result::<String>::Err(anyhow!(
          "instance has no public ip"
        ))
      },
      |instance_id| terminated.lock().unwrap().push(instance_id),
    )
    .await;
    let e = res.unwrap_err();
    assert_eq!(*terminated.lock().unwrap(), ["i-0abc"]);
    let e = format!("{e:#}");
    assert!(e.contains("instance has no public ip"), "{e}");
    assert!(e.contains("i-0abc"), "{e}");
  }

  #[tokio::test]
  async fn a_working_instance_is_not_terminated() {
    let mut terminated = false;
    let ip = terminate_on_err(
      "i-0abc",
      async { anyhow::Ok(String::from("10.0.0.5")) },
      |_| terminated = true,
    )
    .await
    .unwrap();
    assert_eq!(ip, "10.0.0.5");
    assert!(!terminated);
  }
}
