output "api_url" {
  description = "Base URL of the CortexEnv API (plain HTTP — put TLS in front before real use)."
  value       = "http://${aws_instance.cortexenv.public_ip}:${var.api_port}"
}

output "instance_id" {
  description = "EC2 instance id."
  value       = aws_instance.cortexenv.id
}

output "data_volume_id" {
  description = "EBS volume id holding the CortexEnv data directory."
  value       = aws_ebs_volume.data.id
}
