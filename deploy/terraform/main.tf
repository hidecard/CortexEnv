# CortexEnv on a single AWS EC2 instance (example).
#
# EXAMPLE ONLY — see README.md. This has not been applied against a real
# AWS account, and the development VM has no terraform binary, so there
# is no `terraform validate`/`plan` evidence yet. Review every resource
# before use; in particular the security group exposes the API port to
# `allowed_cidr_blocks`, which you must narrow to your own networks.
#
# The instance runs the CortexEnv Docker image (build and push it first,
# or point `container_image` at your registry) with a persistent EBS
# volume mounted for the data directory.

terraform {
  required_version = ">= 1.5"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 5.0"
    }
  }
}

provider "aws" {
  region = var.aws_region
}

data "aws_ami" "debian" {
  most_recent = true
  owners      = ["136693071363"] # Debian

  filter {
    name   = "name"
    values = ["debian-12-amd64-*"]
  }

  filter {
    name   = "virtualization-type"
    values = ["hvm"]
  }
}

resource "aws_security_group" "cortexenv" {
  name        = "${var.name}-api"
  description = "CortexEnv API access"

  ingress {
    description = "CortexEnv API"
    from_port   = var.api_port
    to_port     = var.api_port
    protocol    = "tcp"
    cidr_blocks = var.allowed_cidr_blocks
  }

  egress {
    description = "Outbound (image pulls, package mirrors)"
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }

  tags = {
    Name = "${var.name}-api"
  }
}

resource "aws_ebs_volume" "data" {
  availability_zone = aws_instance.cortexenv.availability_zone
  size              = var.data_volume_gb
  type              = "gp3"
  encrypted         = true

  tags = {
    Name = "${var.name}-data"
  }
}

resource "aws_volume_attachment" "data" {
  device_name = "/dev/sdf"
  volume_id   = aws_ebs_volume.data.id
  instance_id = aws_instance.cortexenv.id
}

resource "aws_instance" "cortexenv" {
  ami                    = data.aws_ami.debian.id
  instance_type          = var.instance_type
  vpc_security_group_ids = [aws_security_group.cortexenv.id]
  key_name               = var.key_name

  # The API key is passed through user_data for this single-node
  # example. For anything beyond a trial, inject it from a secrets
  # manager at boot instead — user_data is visible in the EC2 console.
  user_data = templatefile("${path.module}/user_data.sh.tftpl", {
    container_image = var.container_image
    api_port        = var.api_port
    api_key         = var.api_key
  })

  metadata_options {
    http_tokens = "required" # IMDSv2 only
  }

  root_block_device {
    encrypted = true
  }

  tags = {
    Name = var.name
  }
}
