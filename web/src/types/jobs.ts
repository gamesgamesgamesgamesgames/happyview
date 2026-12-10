export interface Job {
  id: string;
  job_type: string;
  status: string;
  input: unknown;
  progress: unknown;
  result: unknown | null;
  error: string | null;
  created_by: string;
  inherit_auth: boolean;
  started_at: string | null;
  completed_at: string | null;
  created_at: string;
  attempt: number;
  retries: number;
  max_retries: number;
  /** Epoch milliseconds: not claimed before then. */
  not_before: number | null;
  schedule_id: string | null;
}

export interface JobSchedule {
  id: string;
  job_type: string;
  cron: string | null;
  interval_secs: number | null;
  input: unknown;
  enabled: boolean;
  missed: "run_once" | "skip";
  max_retries: number;
  backoff_ms: number | null;
  /** Epoch milliseconds. */
  next_run_at: number;
  last_job_id: string | null;
  /** Epoch milliseconds. */
  last_run_at: number | null;
  created_by: string;
  created_at: string;
  updated_at: string;
  source: "admin" | "project" | "cache";
}

export interface JobSchedulesResponse {
  schedules: JobSchedule[];
}

export interface JobsListResponse {
  jobs: Job[];
  cursor: string | null;
}

export interface JobLog {
  id: string;
  jobId: string;
  level: string;
  message: string;
  createdAt: string;
}

export interface JobLogsResponse {
  logs: JobLog[];
  cursor: string | null;
}
