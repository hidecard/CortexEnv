variable "name" {
  description = "Name prefix for created resources."
  type        = string
  default     = "cortexenv"
}

variable "aws_region" {
  description = "AWS region to deploy into."
  type        = string
  default     = "us-east-1"
}

variable "instance_type" {
  description = "EC2 instance type. Code execution is CPU/memory hungry; size for your workload."
  type        = string
  default     = "t3.large"
}

variable "key_name" {
  description = "Existing EC2 key pair name for SSH, or null for no SSH access."
  type        = string
  default     = null
}

variable "container_image" {
  description = "CortexEnv container image (build the repo Dockerfile and push it to your registry first)."
  type        = string
  default     = "cortexenv:latest"
}

variable "api_port" {
  description = "Host port the API is published on."
  type        = number
  default     = 8080
}

variable "allowed_cidr_blocks" {
  description = "CIDR blocks allowed to reach the API port. Narrow this to your own networks; the default is a placeholder that matches nothing routable."
  type        = list(string)
  default     = ["203.0.113.0/32"] # TEST-NET-3 documentation range — replace me
}

variable "api_key" {
  description = "CortexEnv API key (CORTEXENV_API_KEY). No default: supply via TF_VAR_api_key or a secrets manager, never commit it."
  type        = string
  sensitive   = true
}

variable "data_volume_gb" {
  description = "Size of the persistent EBS volume for the data directory."
  type        = number
  default     = 20
}
