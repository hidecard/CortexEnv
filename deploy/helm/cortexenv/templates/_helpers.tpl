{{/*
Common labels and names for the CortexEnv chart.
*/}}
{{- define "cortexenv.labels" -}}
app.kubernetes.io/name: cortexenv
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/part-of: cortexenv
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}

{{- define "cortexenv.name" -}}
cortexenv
{{- end }}

{{- define "cortexenv.namespace" -}}
{{ .Values.namespace | default .Release.Namespace }}
{{- end }}
