{{- define "dl.name" -}}{{ .Chart.Name }}{{- end }}

{{- define "dl.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}{{ .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else -}}{{ printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" }}{{- end -}}
{{- end }}

{{- define "dl.selectorLabels" -}}
app.kubernetes.io/name: {{ include "dl.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "dl.labels" -}}
{{ include "dl.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end }}

{{- define "dl.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}{{ default (include "dl.fullname" .) .Values.serviceAccount.name }}
{{- else -}}{{ default "default" .Values.serviceAccount.name }}{{- end -}}
{{- end }}

{{- define "dl.credentialsSecret" -}}
{{- default (printf "%s-credentials" (include "dl.fullname" .)) .Values.credentials.existingSecret -}}
{{- end }}

{{- define "dl.usersSecret" -}}
{{- default (printf "%s-users" (include "dl.fullname" .)) .Values.users.existingSecret -}}
{{- end }}

{{/* Stop with a clear message on settings that cannot work. */}}
{{- define "dl.validate" -}}
{{- if not (has .Values.backend (list "doris" "pg")) -}}
{{- fail "backend must be doris or pg" -}}
{{- end -}}
{{- if and .Values.oracle.enabled (or (not .Values.oracle.dsn) (not .Values.oracle.user)) -}}
{{- fail "oracle.enabled needs oracle.dsn and oracle.user" -}}
{{- end -}}
{{- if and (not .Values.users.existingSecret) (not .Values.users.lines) -}}
{{- fail "no sign-in accounts: set users.existingSecret or users.lines" -}}
{{- end -}}
{{- if not .Values.credentials.existingSecret -}}
{{- if and (eq .Values.backend "doris") (not .Values.credentials.dorisPassword) -}}
{{- fail "set credentials.existingSecret (with DORIS_PASSWORD) or credentials.dorisPassword" -}}
{{- end -}}
{{- if and (eq .Values.backend "pg") (not .Values.credentials.pgPassword) -}}
{{- fail "set credentials.existingSecret (with PG_PASSWORD) or credentials.pgPassword" -}}
{{- end -}}
{{- if and .Values.oracle.enabled (not .Values.credentials.oraclePassword) -}}
{{- fail "set credentials.existingSecret (with ORACLE_PASSWORD) or credentials.oraclePassword" -}}
{{- end -}}
{{- end -}}
{{- end }}
