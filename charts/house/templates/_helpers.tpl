{{- define "house.selector" -}}
app.kubernetes.io/name: house
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "house.labels" -}}
{{ include "house.selector" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version }}
{{- end }}

{{- define "house.container" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop: [ALL]
{{- end }}
