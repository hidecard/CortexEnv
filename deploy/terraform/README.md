# Terraform example — single-node CortexEnv on AWS EC2

**Example only (Phase 27, TODO 392).** This configuration has **not**
been applied against a real AWS account, and the development VM has no
`terraform` binary, so there is no `terraform validate` / `plan`
evidence yet. `scripts/validate-terraform.py` performs structural
checks only (required blocks, balanced braces, no hardcoded secrets).
Review every resource before use.

## What it creates

- One EC2 instance (Debian 12) running the CortexEnv Docker image via
  `user_data.sh.tftpl`, restarted by Docker unless stopped.
- An encrypted EBS volume mounted at `/var/lib/cortexenv` for the data
  directory, so jobs/artifacts survive instance replacement of the
  root disk (not of the volume itself — snapshot it for backups).
- A security group exposing only the API port, only to
  `allowed_cidr_blocks` (default is a TEST-NET-3 placeholder that
  matches nothing — set it to your own networks).
- IMDSv2 required, encrypted root volume.

## Before you apply

1. Build and push the image from the repo `Dockerfile`, then set
   `container_image` to your registry reference. `cortexenv:latest`
   does not exist on a public registry.
2. Supply the API key out of band — it has no default on purpose:

   ```bash
   export TF_VAR_api_key='...'   # or use a secrets manager
   ```

   Note the example passes the key through `user_data`, which is
   visible in the EC2 console. For anything beyond a trial, fetch it
   from AWS Secrets Manager / SSM Parameter Store at boot instead.
3. The API is plain HTTP on the published port. Put TLS in front
   (ALB, Caddy, nginx) before exposing it beyond a private network —
   see `deploy/Caddyfile.pilot` for the pilot setup.
4. Single node only: no autoscaling, no multi-node worker pool, no
   multi-region (separate TODO items, still open).

## Usage (once reviewed)

```bash
cd deploy/terraform
terraform init
terraform plan -var allowed_cidr_blocks='["198.51.100.0/24"]'
terraform apply
terraform output api_url
curl "$(terraform output -raw api_url)/health"
```
