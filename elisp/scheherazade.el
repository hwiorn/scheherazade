;;; scheherazade.el --- Bidirectional Emacs bridge for Scheherazade MCP -*- lexical-binding: t; -*-

;; Author: Tim Lee <hwiorn@gmail.com>
;; Version: 0.10.0
;; Package-Requires: ((emacs "29.1"))
;; Keywords: tools, lsp, mcp, ediff, magit, xref

;;; Commentary:
;; Complete bidirectional Emacs integration for the Scheherazade Rust MCP server:
;; - Idle-debounced Unix Domain Socket JSON-RPC 2.0 IPC (buffer/cursor/region/flymake)
;; - Shared Neovim/Emacs Mason `bin/' PATH injection + Tabulated Mason UI
;; - GitHub Release binary installer with built-in SHA-256 verification
;; - Interactive `ediff' approval/rejection callbacks
;; - Magit integration (AI edit review + pre-commit blast-radius Org report)
;; - Native `xref' backend + multi-format document/symbol fuzzy search
;; - Embedded `xwidget-webkit' interactive Rust HTML/JS graph dashboard
;; - `*compilation*' `slim_log' Line-1 fault pinner + explicit context pinning
;; - `project.el' auto-socket switcher + mode-line indicator
;; - `transient' command hub, `eglot'/`lsp-mode' auto-provisioning, `embark' actions

;;; Code:

(require 'cl-lib)
(require 'compile)
(require 'ediff)
(require 'flymake)
(require 'json)
(require 'project)
(require 'subr-x)
(require 'tabulated-list)
(require 'url)
(require 'xref)

;; Optional external package declarations (clean byte-compile without hard deps)
(declare-function magit-status "magit-status" (&optional directory cache))
(declare-function xwidget-webkit-browse-url "xwidget" (url &optional new-session))
(declare-function flycheck-overlay-errors-in "flycheck" (beg end))
(declare-function flycheck-error-line "flycheck" (err))
(declare-function flycheck-error-level "flycheck" (err))
(declare-function flycheck-error-message "flycheck" (err))
(declare-function eglot-ensure "eglot" ())
(declare-function lsp "lsp-mode" (&optional arg))
(declare-function org-display-inline-images "org" (&optional include-linked refresh beg end))
(defvar flycheck-mode)
(defvar embark-keymap-alist)

(defgroup scheherazade nil
  "Scheherazade Rust MCP & Mason-LSP bridge."
  :group 'tools)

(defcustom scheherazade-mason-dir
  (expand-file-name "nvim/mason"
                    (or (getenv "XDG_DATA_HOME")
                        (expand-file-name "~/.local/share")))
  "Shared Mason root directory used by Neovim, Emacs, and Scheherazade."
  :type 'directory
  :group 'scheherazade)

(defcustom scheherazade-binary "scheherazade"
  "Path to the `scheherazade' Rust executable."
  :type 'string
  :group 'scheherazade)

(defcustom scheherazade-github-repo "hwiorn/scheherazade"
  "GitHub repository (`owner/repo') used to download prebuilt release binaries."
  :type 'string
  :group 'scheherazade)

(defcustom scheherazade-install-dir (expand-file-name "~/.local/bin")
  "Directory where `scheherazade-install-binary' installs the executable."
  :type 'directory
  :group 'scheherazade)

(defcustom scheherazade-auto-upgrade t
  "When non-nil, automatically download/upgrade when binary is older than required."
  :type 'boolean
  :group 'scheherazade)

;;;###autoload
(defconst scheherazade-required-version "0.10.0"
  "Minimum `scheherazade' CLI version required by this Elisp package.")

(defvar scheherazade--verified-bin-stamp nil
  "Cons (TRUENAME . MTIME) of the last verified `scheherazade' binary.")

(defcustom scheherazade-idle-delay 0.3
  "Seconds of Emacs idle time before pushing context updates to Scheherazade."
  :type 'number
  :group 'scheherazade)

(defcustom scheherazade-auto-connect t
  "When non-nil, `scheherazade-mode' auto-switches Unix sockets per project."
  :type 'boolean
  :group 'scheherazade)

(defcustom scheherazade-mode-lsp-map
  '((rust-mode . "rust-analyzer")
    (rust-ts-mode . "rust-analyzer")
    (python-mode . "pyright")
    (python-ts-mode . "pyright")
    (typescript-mode . "typescript-language-server")
    (typescript-ts-mode . "typescript-language-server")
    (tsx-ts-mode . "typescript-language-server")
    (js-mode . "typescript-language-server")
    (js-ts-mode . "typescript-language-server")
    (go-mode . "gopls")
    (go-ts-mode . "gopls")
    (c-mode . "clangd")
    (c++-mode . "clangd")
    (c-ts-mode . "clangd")
    (c++-ts-mode . "clangd")
    (lua-mode . "lua-language-server")
    (sh-mode . "bash-language-server"))
  "Alist mapping Emacs major modes to Mason LSP package names."
  :type '(alist :key-type symbol :value-type string)
  :group 'scheherazade)

(defvar scheherazade--process nil
  "Active Unix Domain Socket process connected to Scheherazade.")

(defvar scheherazade--current-socket nil
  "Socket path currently connected by `scheherazade--process'.")

(defvar scheherazade--idle-timer nil
  "Idle timer for debounced context push.")

(defvar scheherazade--last-context-hash nil
  "Hash of last pushed context payload to skip redundant IPC traffic.")

(defvar scheherazade--ediff-reviews (make-hash-table :test 'equal)
  "Map of review-id -> plist (:file ORIG :proposed-file PROP :buffer BUF).")

(defvar-local scheherazade--buffer-review-id nil
  "Buffer-local Scheherazade review ID attached to a proposed ediff buffer.")

(defvar scheherazade--dashboard-process nil
  "Running `scheherazade dashboard' process.")

(defvar scheherazade--ipc-buffer ""
  "Pending incomplete NDJSON line buffer for the Unix Domain Socket stream.")

(defvar scheherazade--dashboard-buffer ""
  "Pending stdout accumulator for detecting the dashboard HTTP URL.")

;;; ============================================================================
;;; 1. Mason Shared PATH & Release Binary Downloader
;;; ============================================================================

;;;###autoload
(defun scheherazade-setup-mason-path ()
  "Prepend shared Mason `bin/' directory to `exec-path' and `PATH'."
  (interactive)
  (let ((bin-dir (expand-file-name "bin" scheherazade-mason-dir)))
    (when (file-directory-p bin-dir)
      (add-to-list 'exec-path bin-dir)
      (unless (string-match-p (regexp-quote bin-dir) (or (getenv "PATH") ""))
        (setenv "PATH" (concat bin-dir path-separator (or (getenv "PATH") "")))))))

(defun scheherazade--detect-target ()
  "Return the release target triple for the current OS and CPU architecture."
  (let ((arch (car (split-string system-configuration "-"))))
    (cond
     ((and (eq system-type 'darwin) (member arch '("aarch64" "arm64")))
      "aarch64-apple-darwin")
     ((and (eq system-type 'darwin) (string= arch "x86_64"))
      "x86_64-apple-darwin")
     ((and (eq system-type 'gnu/linux) (member arch '("aarch64" "arm64")))
      "aarch64-unknown-linux-gnu")
     ((and (eq system-type 'gnu/linux) (string= arch "x86_64"))
      "x86_64-unknown-linux-gnu")
     ((and (memq system-type '(windows-nt ms-dos cygwin))
           (member arch '("aarch64" "arm64")))
      "aarch64-pc-windows-msvc")
     ((memq system-type '(windows-nt ms-dos cygwin))
      "x86_64-pc-windows-msvc")
     (t
      (user-error "Unsupported platform (%s / %s); build from source with cargo"
                  system-type system-configuration)))))

(defun scheherazade--http-get-string (url)
  "Fetch URL synchronously and return the HTTP response body as a string."
  (let* ((url-user-agent (format "scheherazade-elisp/%s" scheherazade-required-version))
         (buf (url-retrieve-synchronously url t t 30)))
    (unless buf
      (error "Scheherazade: failed to fetch %s" url))
    (unwind-protect
        (with-current-buffer buf
          (goto-char (point-min))
          (re-search-forward "\r?\n\r?\n")
          (buffer-substring-no-properties (point) (point-max)))
      (kill-buffer buf))))

(defun scheherazade--latest-release-tag ()
  "Resolve the latest GitHub Release tag name for `scheherazade-github-repo'."
  (let* ((api-url (format "https://api.github.com/repos/%s/releases/latest"
                          scheherazade-github-repo))
         (body (scheherazade--http-get-string api-url))
         (data (json-parse-string body :object-type 'plist))
         (tag (plist-get data :tag_name)))
    (unless (and (stringp tag) (not (string-empty-p tag)))
      (error "Scheherazade: could not resolve latest release tag from %s" api-url))
    tag))

(defun scheherazade--verify-sha256 (archive-file sums-url archive-name)
  "Require one matching SHA-256 for ARCHIVE-FILE as ARCHIVE-NAME at SUMS-URL."
  (let* ((sums (scheherazade--http-get-string sums-url))
         (entries (cl-loop for line in (split-string sums "\n" t)
                           for parts = (split-string line)
                           when (and (cadr parts)
                                     (string= (string-remove-prefix "*" (cadr parts))
                                              archive-name))
                           collect parts))
         (expected (caar entries)))
    (unless (and (length= entries 1) (length= (car entries) 2)
                 (string-match-p "\\`[[:xdigit:]]\\{64\\}\\'" expected))
      (error "Scheherazade: missing or invalid SHA-256 for %s" archive-name))
    (let ((actual (with-temp-buffer
                    (set-buffer-multibyte nil)
                    (insert-file-contents-literally archive-file)
                    (secure-hash 'sha256 (current-buffer)))))
      (unless (string= (downcase expected) actual)
        (error "Scheherazade: SHA-256 mismatch for %s (expected %s, got %s)"
               archive-name expected actual)))))

;;;###autoload
(defun scheherazade-install-binary (&optional version)
  "Download the bare Scheherazade binary into `scheherazade-install-dir'.
When VERSION is nil, empty, or \"latest\", fetches the latest GitHub Release.
Verifies SHA-256 against SHA256SUMS.txt, installs the binary directly
without extracting an archive, updates `scheherazade-binary', and adds
`scheherazade-install-dir' to `exec-path'."
  (interactive
   (list (let ((v (read-string "Scheherazade release tag (blank for latest): ")))
           (unless (string-empty-p (string-trim v)) (string-trim v)))))
  (let* ((target (scheherazade--detect-target))
         (is-win (string-suffix-p "windows-msvc" target))
         (tag (if (or (null version) (string-empty-p version) (string= version "latest"))
                  (scheherazade--latest-release-tag)
                version))
         (asset-name (format "scheherazade-%s%s" target (if is-win ".exe" "")))
         (bin-name (if is-win "scheherazade.exe" "scheherazade"))
         (base-url (format "https://github.com/%s/releases/download/%s"
                           scheherazade-github-repo tag))
         (asset-url (format "%s/%s" base-url asset-name))
         (sums-url (format "%s/SHA256SUMS.txt" base-url))
         (dest-bin (expand-file-name bin-name scheherazade-install-dir))
         (tmp-file (progn
                     (make-directory scheherazade-install-dir t)
                     (make-temp-file (concat dest-bin "-")))))
    (unwind-protect
        (progn
          (message "Scheherazade: downloading %s..." asset-url)
          (url-copy-file asset-url tmp-file t)
          (scheherazade--verify-sha256 tmp-file sums-url asset-name)
          (set-file-modes tmp-file #o755)
          (rename-file tmp-file dest-bin t)
          (setq scheherazade-binary dest-bin
                scheherazade--verified-bin-stamp nil)
          (add-to-list 'exec-path scheherazade-install-dir)
          (message "Scheherazade %s installed to %s" tag dest-bin)
          dest-bin)
      (when (file-exists-p tmp-file)
        (delete-file tmp-file)))))

(defun scheherazade--local-bin-path ()
  "Return the default installed binary path inside `scheherazade-install-dir'."
  (expand-file-name
   (if (memq system-type '(windows-nt ms-dos cygwin))
       "scheherazade.exe"
     "scheherazade")
   scheherazade-install-dir))

(defun scheherazade--binary-version-ok-p (bin)
  "Return non-nil if BIN reports semver >= `scheherazade-required-version'.
Rejects prerelease versions (e.g. `0.2.0-rc.1') before the required release."
  (let* ((out (ignore-errors
                (with-temp-buffer
                  (when (zerop (call-process bin nil t nil "--version"))
                    (string-trim (buffer-string)))))))
    (when (and out
               (string-match
                "\\([0-9]+\\.[0-9]+\\.[0-9]+\\)\\(-[0-9A-Za-z.-]+\\)?"
                out))
      (let ((base (match-string 1 out))
            (pre (match-string 2 out)))
        (if pre
            ;; Prerelease of X.Y.Z is strictly less than stable X.Y.Z
            (version< scheherazade-required-version base)
          (version<= scheherazade-required-version base))))))

;;;###autoload
(defun scheherazade-ensure-binary ()
  "Ensure `scheherazade' binary exists and meets `scheherazade-required-version'.
Downloads when missing and upgrades when `scheherazade-auto-upgrade' is set."
  (interactive)
  (let* ((bin (or (executable-find scheherazade-binary)
                  (let ((local-bin (scheherazade--local-bin-path)))
                    (when (file-executable-p local-bin)
                      (setq scheherazade-binary local-bin)
                      local-bin))
                  (scheherazade-install-binary)))
         (real-bin (file-truename bin))
         (stamp (cons real-bin
                      (file-attribute-modification-time (file-attributes real-bin)))))
    (unless (equal stamp scheherazade--verified-bin-stamp)
      (if (scheherazade--binary-version-ok-p bin)
          (setq scheherazade--verified-bin-stamp stamp)
        (if scheherazade-auto-upgrade
            (progn
              (message "Scheherazade: upgrading binary %s to >= %s..."
                       bin scheherazade-required-version)
              (setq bin (scheherazade-install-binary)
                    real-bin (file-truename bin)
                    stamp (cons real-bin
                                (file-attribute-modification-time (file-attributes real-bin))))
              (if (scheherazade--binary-version-ok-p bin)
                  (setq scheherazade--verified-bin-stamp stamp)
                (user-error
                 "Scheherazade binary %s is still older than %s after upgrade"
                 bin scheherazade-required-version)))
          (user-error
           "Scheherazade binary %s is older than %s; run M-x scheherazade-install-binary to upgrade"
           bin scheherazade-required-version))))
    bin))

;;;###autoload
(defun scheherazade-ensure-binary-async (&optional callback)
  "Asynchronously ensure `scheherazade' binary is installed and up to date.
Intended for Elpaca `:post-build' or startup hooks so downloads never block.
Calls CALLBACK with non-nil on success."
  (interactive)
  (let* ((existing (or (executable-find scheherazade-binary)
                       (let ((local-bin (scheherazade--local-bin-path)))
                         (when (file-executable-p local-bin) local-bin)))))
    (if (and existing (scheherazade--binary-version-ok-p existing))
        (progn
          (setq scheherazade-binary existing)
          (when (functionp callback) (funcall callback t)))
      (let* ((emacs-bin (expand-file-name invocation-name invocation-directory))
             (lib-file (or (locate-library "scheherazade")
                           (symbol-file 'scheherazade-ensure-binary)))
             (lib-dir (and lib-file (file-name-directory lib-file)))
             (eval-expr (format
                         "(progn (setq scheherazade-github-repo %S scheherazade-install-dir %S scheherazade-auto-upgrade t) (scheherazade-ensure-binary))"
                         scheherazade-github-repo
                         scheherazade-install-dir))
             (buf (get-buffer-create " *scheherazade-binary-install*")))
        (if (not (and lib-dir (file-executable-p emacs-bin)))
            (let ((ok (ignore-errors (scheherazade-ensure-binary) t)))
              (when (functionp callback) (funcall callback ok)))
          (message "Scheherazade: installing/upgrading binary (>= %s) in background..."
                   scheherazade-required-version)
          (make-process
           :name "scheherazade-install-binary"
           :buffer buf
           :command (list emacs-bin "--batch" "-Q"
                          "-L" lib-dir
                          "-l" "scheherazade"
                          "--eval" eval-expr)
           :noquery t
           :sentinel
           (lambda (proc _event)
             (when (memq (process-status proc) '(exit signal))
               (let ((ok (and (eq (process-status proc) 'exit)
                              (zerop (process-exit-status proc)))))
                 (when ok
                   (let ((dest (scheherazade--local-bin-path)))
                     (when (file-executable-p dest)
                       (setq scheherazade-binary dest
                             scheherazade--verified-bin-stamp nil)
                       (add-to-list 'exec-path scheherazade-install-dir))))
                 (message "Scheherazade binary %s"
                          (if ok "ready" "install failed (see *scheherazade-binary-install*)"))
                 (when (functionp callback)
                   (funcall callback ok)))))))))))

;;; ============================================================================
;;; 2. Project & CLI-JSON Helpers
;;; ============================================================================

(defun scheherazade--project-root ()
  "Return the active project root directory or `default-directory'."
  (expand-file-name
   (or (when-let* ((proj (project-current nil)))
         (project-root proj))
       default-directory)))

(defun scheherazade--treesit-dir ()
  "Return the active Emacs Tree-sitter grammar directory."
  (let* ((raw (getenv "SCHEHERAZADE_TREESIT_DIR"))
         (trimmed (and raw (string-trim raw)))
         (disabled (and trimmed
                        (member (downcase trimmed) '("" "none" "off" "0"))))
         (first-dir (and trimmed (not disabled)
                         (car (split-string trimmed path-separator t)))))
    (or first-dir
        (expand-file-name "tree-sitter" user-emacs-directory))))

(defun scheherazade--cli-json (&rest args)
  "Run `scheherazade' CLI with ARGS for current project and parse JSON output."
  (let* ((bin (scheherazade-ensure-binary))
         (root (scheherazade--project-root))
         (full-args (append (list "--project" root "--json") args))
         (process-environment
          (if (getenv "SCHEHERAZADE_TREESIT_DIR")
              process-environment
            (cons (format "SCHEHERAZADE_TREESIT_DIR=%s" (scheherazade--treesit-dir))
                  process-environment))))
    (with-temp-buffer
      (let ((exit (apply #'call-process bin nil t nil full-args)))
        (unless (zerop exit)
          (error "Scheherazade CLI failed (%s): %s" exit (buffer-string)))
        (goto-char (point-min))
        (json-parse-buffer :object-type 'plist :array-type 'list)))))

;;; ============================================================================
;;; 3. Bidirectional Unix Domain Socket IPC + Idle Debounce + Diagnostics + Pins
;;; ============================================================================

(defun scheherazade--connected-p ()
  "Return non-nil when connected to a live Scheherazade IPC socket."
  (and scheherazade--process (process-live-p scheherazade--process)))

(defun scheherazade--send-rpc (method params)
  "Send a JSON-RPC 2.0 notification METHOD with PARAMS over Unix Socket."
  (when (scheherazade--connected-p)
    (let ((payload (json-serialize `(:jsonrpc "2.0" :method ,method :params ,params))))
      (process-send-string scheherazade--process (concat payload "\n")))))

(defun scheherazade--collect-diagnostics ()
  "Collect current buffer diagnostics from `flymake' or `flycheck'."
  (let ((out '()))
    (when (bound-and-true-p flymake-mode)
      (dolist (diag (flymake-diagnostics))
        (push `(:line ,(line-number-at-pos (flymake-diagnostic-beg diag))
                :severity ,(symbol-name (flymake-diagnostic-type diag))
                :message ,(flymake-diagnostic-text diag))
              out)))
    (when (and (null out)
               (bound-and-true-p flycheck-mode)
               (fboundp 'flycheck-overlay-errors-in))
      (dolist (err (flycheck-overlay-errors-in (point-min) (point-max)))
        (push `(:line ,(or (flycheck-error-line err) 1)
                :severity ,(symbol-name (or (flycheck-error-level err) 'warning))
                :message ,(or (flycheck-error-message err) ""))
              out)))
    (vconcat (nreverse out))))

(defun scheherazade-push-context (&optional force)
  "Push buffer, cursor, region, and diagnostics to Scheherazade.
When FORCE is nil, skips redundant identical payloads."
  (when (scheherazade--connected-p)
    (let* ((file (buffer-file-name))
           (region (when (use-region-p)
                     (buffer-substring-no-properties (region-beginning) (region-end))))
           (open (cl-remove-if-not #'identity
                                   (mapcar #'buffer-file-name (buffer-list))))
           (diags (scheherazade--collect-diagnostics))
           (params `(:connected t
                     :current_file ,(or file :null)
                     :line ,(line-number-at-pos)
                     :column ,(current-column)
                     :selected_region ,(or region :null)
                     :open_buffers ,(vconcat open)
                     :diagnostics ,diags))
           (hash (sxhash-equal params)))
      (when (or force (not (equal hash scheherazade--last-context-hash)))
        (setq scheherazade--last-context-hash hash)
        (scheherazade--send-rpc "context/update" params)))))

;;;###autoload
(defun scheherazade-pin-region ()
  "Pin active region (or current line) into Scheherazade live AI context."
  (interactive)
  (let* ((file (or (buffer-file-name) (buffer-name)))
         (beg (if (use-region-p) (region-beginning) (line-beginning-position)))
         (end (if (use-region-p) (region-end) (line-end-position)))
         (start-line (line-number-at-pos beg))
         (end-line (line-number-at-pos end))
         (text (buffer-substring-no-properties beg end)))
    (scheherazade--send-rpc
     "context/pin"
     `(:file_path ,file :start_line ,start-line :end_line ,end-line :text ,text))
    (message "Scheherazade: pinned %s:L%d-%d" (file-name-nondirectory file) start-line end-line)))

;;;###autoload
(defun scheherazade-clear-pins ()
  "Clear all pinned code snippets in Scheherazade."
  (interactive)
  (scheherazade--send-rpc "context/clear_pins" '())
  (message "Scheherazade: cleared pinned contexts."))

(defun scheherazade--open-url (url)
  "Open URL in embedded `xwidget-webkit' when available, else `browse-url'."
  (if (and (featurep 'xwidget-internal) (fboundp 'xwidget-webkit-browse-url))
      (progn
        (when (one-window-p) (split-window-right))
        (other-window 1)
        (xwidget-webkit-browse-url url))
    (browse-url url)))

(defun scheherazade--handle-rpc-line (line)
  "Handle one NDJSON RPC LINE from the Scheherazade Rust server."
  (condition-case err
      (let* ((msg (json-parse-string line :object-type 'plist))
             (method (plist-get msg :method))
             (params (plist-get msg :params)))
        (pcase method
          ("emacs/open"
           (let ((file (plist-get params :file_path))
                 (lnum (or (plist-get params :line) 1)))
             (find-file file)
             (goto-char (point-min))
             (forward-line (max 0 (1- lnum)))
             (recenter)
             (when (and (derived-mode-p 'org-mode) (fboundp 'org-display-inline-images))
               (org-display-inline-images t))))
          ("emacs/magit-status"
           (let ((repo (plist-get params :repo_root)))
             (if (fboundp 'magit-status)
                 (magit-status repo)
               (vc-dir repo))))
          ("emacs/open-url"
           (when-let* ((url (plist-get params :url)))
             (scheherazade--open-url url)))
          ("emacs/ediff"
           (let* ((review-id (plist-get params :review_id))
                  (orig (plist-get params :file_path))
                  (prop (plist-get params :proposed_file_path))
                  (prop-buf (find-file-noselect prop)))
             (with-current-buffer prop-buf
               (setq-local scheherazade--buffer-review-id review-id))
             (puthash review-id
                      (list :file orig :proposed-file prop :buffer prop-buf)
                      scheherazade--ediff-reviews)
             (ediff-files orig prop)
             (message "Scheherazade ediff [%s]: M-x scheherazade-ediff-approve / reject"
                      review-id)))))
    (error (message "Scheherazade RPC parse error: %s" err))))

(defun scheherazade--resolve-review-id ()
  "Resolve the target ediff review ID from buffer-local state or prompt."
  (or scheherazade--buffer-review-id
      (let ((keys (hash-table-keys scheherazade--ediff-reviews)))
        (cond
         ((null keys) (user-error "No pending Scheherazade ediff review"))
         ((= (length keys) 1) (car keys))
         (t (completing-read "Select Scheherazade ediff review: " keys nil t))))))

(defun scheherazade--cleanup-review (review-id)
  "Remove REVIEW-ID from active table and delete its temporary proposed file."
  (when-let* ((entry (gethash review-id scheherazade--ediff-reviews)))
    (remhash review-id scheherazade--ediff-reviews)
    (let ((prop-file (plist-get entry :proposed-file)))
      (when (and (stringp prop-file) (file-exists-p prop-file))
        (ignore-errors (delete-file prop-file))))))

;;;###autoload
(defun scheherazade-ediff-approve (&optional review-id)
  "Approve Scheherazade ediff REVIEW-ID and send final buffer content."
  (interactive)
  (unless (scheherazade--connected-p)
    (user-error "Scheherazade IPC is not connected"))
  (let* ((rid (or review-id (scheherazade--resolve-review-id)))
         (entry (gethash rid scheherazade--ediff-reviews))
         (buf (plist-get entry :buffer)))
    (unless (and entry (buffer-live-p buf))
      (user-error "Proposed buffer for review %s is no longer live; refusing empty approval" rid))
    (let ((final (with-current-buffer buf
                   (buffer-substring-no-properties (point-min) (point-max)))))
      (scheherazade--send-rpc
       "ediff/decision"
       `(:review_id ,rid :status "approved" :final_content ,final))
      (scheherazade--cleanup-review rid)
      (message "Scheherazade: ediff review %s approved." rid))))

;;;###autoload
(defun scheherazade-ediff-reject (&optional review-id)
  "Reject Scheherazade ediff REVIEW-ID."
  (interactive)
  (unless (scheherazade--connected-p)
    (user-error "Scheherazade IPC is not connected"))
  (let ((rid (or review-id (scheherazade--resolve-review-id))))
    (scheherazade--send-rpc
     "ediff/decision"
     `(:review_id ,rid :status "rejected" :final_content :null))
    (scheherazade--cleanup-review rid)
    (message "Scheherazade: ediff review %s rejected." rid)))

;;;###autoload
(defun scheherazade-connect (socket-path)
  "Connect to Scheherazade Unix Domain Socket at SOCKET-PATH."
  (interactive "fScheherazade socket path: ")
  (scheherazade-setup-mason-path)
  (when (scheherazade--connected-p)
    (delete-process scheherazade--process))
  (setq scheherazade--current-socket socket-path)
  (setq scheherazade--ipc-buffer "")
  (setq scheherazade--process
        (make-network-process
         :name "scheherazade-ipc"
         :family 'local
         :service socket-path
         :coding 'utf-8
         :sentinel (lambda (proc _event)
                     (unless (process-live-p proc)
                       (setq scheherazade--current-socket nil))
                     (force-mode-line-update t))
         :filter (lambda (_proc chunk)
                   (setq scheherazade--ipc-buffer
                         (concat scheherazade--ipc-buffer chunk))
                   (while (string-match "\n" scheherazade--ipc-buffer)
                     (let ((line (substring scheherazade--ipc-buffer 0 (match-beginning 0))))
                       (setq scheherazade--ipc-buffer
                             (substring scheherazade--ipc-buffer (match-end 0)))
                       (unless (string-empty-p line)
                         (scheherazade--handle-rpc-line line)))))))
  (when (timerp scheherazade--idle-timer)
    (cancel-timer scheherazade--idle-timer))
  (setq scheherazade--idle-timer
        (run-with-idle-timer scheherazade-idle-delay t #'scheherazade-push-context))
  (scheherazade-push-context t)
  (force-mode-line-update t)
  (message "Scheherazade connected to %s" socket-path))

;;;###autoload
(defun scheherazade-auto-connect-project ()
  "Connect automatically to the active project's Scheherazade Unix Socket if live."
  (interactive)
  (condition-case nil
      (let* ((res (scheherazade--cli-json "query" "socket-path"))
             (sock (plist-get res :socket_path)))
        (when (and (stringp sock)
                   (file-exists-p sock)
                   (not (and (scheherazade--connected-p)
                             (equal sock scheherazade--current-socket))))
          (scheherazade-connect sock)))
    (error nil)))

;;; ============================================================================
;;; 4. Native `xref' Backend & Multi-Format Document / Symbol Search
;;; ============================================================================

(defun scheherazade-xref-backend ()
  "Xref backend identifier for Scheherazade."
  'scheherazade)

(cl-defmethod xref-backend-identifier-at-point ((_backend (eql scheherazade)))
  "Return symbol at point for Scheherazade xref."
  (thing-at-point 'symbol t))

(cl-defmethod xref-backend-definitions ((_backend (eql scheherazade)) identifier)
  "Lookup exact IDENTIFIER definitions from Scheherazade SQLite AST index."
  (let* ((root (scheherazade--project-root))
         (res (scheherazade--cli-json "query" "symbol" "--exact" identifier))
         (syms (plist-get res :symbols)))
    (mapcar (lambda (s)
              (xref-make
               (or (plist-get s :signature) (plist-get s :fqname))
               (xref-make-file-location
                (expand-file-name (plist-get s :file_path) root)
                (or (plist-get s :start_line) 1)
                0)))
            syms)))

(cl-defmethod xref-backend-references ((_backend (eql scheherazade)) identifier)
  "Lookup IDENTIFIER 1-hop callers from Scheherazade context graph."
  (let* ((root (scheherazade--project-root))
         (res (scheherazade--cli-json "query" "references" identifier))
         (refs (plist-get res :references)))
    (mapcar (lambda (sym)
              (xref-make
               (or (plist-get sym :fqname) (plist-get sym :name))
               (xref-make-file-location
                (expand-file-name (plist-get sym :file_path) root)
                (or (plist-get sym :start_line) 1)
                0)))
            refs)))

(cl-defmethod xref-backend-apropos ((_backend (eql scheherazade)) pattern)
  "Search project-wide Tree-sitter symbols matching regex PATTERN without LSP."
  (let* ((root (scheherazade--project-root))
         (res (scheherazade--cli-json "query" "symbol" "--regex" "--limit" "200" pattern))
         (syms (plist-get res :symbols)))
    (mapcar (lambda (s)
              (xref-make
               (or (plist-get s :signature) (plist-get s :fqname))
               (xref-make-file-location
                (expand-file-name (plist-get s :file_path) root)
                (or (plist-get s :start_line) 1)
                0)))
            syms)))

;;;###autoload
(defun scheherazade-enable-xref ()
  "Register Scheherazade as a fallback `xref' backend in the current buffer."
  (interactive)
  (add-hook 'xref-backend-functions #'scheherazade-xref-backend 90 t))

;;;###autoload
(defun scheherazade-search-symbol (query)
  "Search indexed code symbols matching QUERY and jump to definition."
  (interactive "sScheherazade symbol query: ")
  (let* ((root (scheherazade--project-root))
         (res (scheherazade--cli-json "query" "symbol" query))
         (syms (plist-get res :symbols))
         (table (mapcar (lambda (s)
                          (cons (format "%s  [%s:%d]  %s"
                                        (plist-get s :name)
                                        (plist-get s :file_path)
                                        (plist-get s :start_line)
                                        (plist-get s :signature))
                                s))
                        syms))
         (completion-extra-properties '(:category scheherazade-symbol))
         (choice (completing-read "Symbol: " table nil t))
         (sym (cdr (assoc choice table))))
    (when sym
      (find-file (expand-file-name (plist-get sym :file_path) root))
      (goto-char (point-min))
      (forward-line (max 0 (1- (or (plist-get sym :start_line) 1))))
      (recenter))))

;;;###autoload
(defun scheherazade-search-docs (query)
  "Search PDF/DOCX/PPTX/XLSX/HWPX/HWP/Org/MD documents matching QUERY."
  (interactive "sScheherazade document query: ")
  (let* ((root (scheherazade--project-root))
         (res (scheherazade--cli-json "query" "docs" query))
         (hits (plist-get res :hits))
         (table (mapcar (lambda (h)
                          (cons (format "%s (%s L%d): %s"
                                        (plist-get h :file_path)
                                        (plist-get h :page_or_sheet)
                                        (plist-get h :line_no)
                                        (plist-get h :text))
                                h))
                        hits))
         (choice (completing-read "Document hit: " table nil t))
         (hit (cdr (assoc choice table))))
    (when hit
      (find-file (expand-file-name (plist-get hit :file_path) root))
      (when (member (file-name-extension (plist-get hit :file_path)) '("md" "org" "txt"))
        (goto-char (point-min))
        (forward-line (max 0 (1- (or (plist-get hit :line_no) 1))))))))

;;; ============================================================================
;;; 5. Magit Blast-Radius Report & `*compilation*' `slim_log'
;;; ============================================================================

;;;###autoload
(defun scheherazade-magit-impact ()
  "Analyze blast radius of dirty Git files and display an Org report."
  (interactive)
  (let* ((root (scheherazade--project-root))
         (default-directory root)
         (changed (split-string
                   (shell-command-to-string "git diff --name-only HEAD")
                   "\n" t))
         (cycles (plist-get (scheherazade--cli-json "query" "cycles") :cycles))
         (buf (get-buffer-create "*scheherazade-impact*")))
    (with-current-buffer buf
      (erase-buffer)
      (insert (format "#+TITLE: Scheherazade Pre-Commit Impact (%s)\n\n"
                      (file-name-nondirectory (directory-file-name root))))
      (insert "* Changed Files & Blast Radius\n")
      (if (null changed)
          (insert "- Working tree clean.\n")
        (dolist (f changed)
          (let* ((res (scheherazade--cli-json "query" "impact" f))
                 (reps (plist-get res :reports)))
            (insert (format "** [[file:%s][%s]]\n" (expand-file-name f root) f))
            (dolist (r reps)
              (dolist (a (plist-get r :affected_symbols))
                (insert (format "- [[file:%s::%d][%s]]\n"
                                (expand-file-name (plist-get a :file_path) root)
                                (or (plist-get a :start_line) 1)
                                (plist-get a :fqname))))))))
      (insert "\n* Tarjan Dependency Cycles\n")
      (if (null cycles)
          (insert "- No circular dependencies detected.\n")
        (dolist (cyc cycles)
          (insert (format "- %s\n" (mapconcat #'identity cyc " -> ")))))
      (org-mode)
      (goto-char (point-min)))
    (pop-to-buffer buf)))

;;;###autoload
(defun scheherazade-slim-compilation ()
  "Compress `*compilation*' with `scheherazade slim-log' (Line-1 fault pinned)."
  (interactive)
  (let ((comp-buf (get-buffer "*compilation*")))
    (unless comp-buf
      (user-error "No *compilation* buffer found"))
    (let* ((bin (scheherazade-ensure-binary))
           (raw (with-current-buffer comp-buf (buffer-string)))
           (out-buf (get-buffer-create "*scheherazade-slim-log*")))
      (with-current-buffer out-buf
        (let ((inhibit-read-only t))
          (erase-buffer)
          (insert raw)
          (call-process-region (point-min) (point-max) bin t t nil "slim-log")
          (compilation-mode)
          (goto-char (point-min))))
      (pop-to-buffer out-buf))))

;;; ============================================================================
;;; 6. Interactive Rust HTML/JS Dashboard (`xwidget-webkit' + Browser Fallback)
;;; ============================================================================

;;;###autoload
(defun scheherazade-dashboard ()
  "Launch Scheherazade interactive HTML/JS dashboard and open it in Emacs."
  (interactive)
  (let* ((bin (scheherazade-ensure-binary))
         (root (scheherazade--project-root))
         (buf (get-buffer-create "*scheherazade-dashboard*")))
    (when (and scheherazade--dashboard-process
               (process-live-p scheherazade--dashboard-process))
      (delete-process scheherazade--dashboard-process))
    (setq scheherazade--dashboard-buffer "")
    (setq scheherazade--dashboard-process
          (make-process
           :name "scheherazade-dashboard"
           :buffer buf
           :command (list bin "--project" root "dashboard" "--emacs")
           :filter (lambda (proc chunk)
                     (with-current-buffer (process-buffer proc)
                       (goto-char (point-max))
                       (insert chunk))
                     (setq scheherazade--dashboard-buffer
                           (concat scheherazade--dashboard-buffer chunk))
                     (when (string-match "\\(http://127\\.0\\.0\\.1:[0-9]+\\)"
                                         scheherazade--dashboard-buffer)
                       (let ((url (match-string 1 scheherazade--dashboard-buffer)))
                         (setq scheherazade--dashboard-buffer "")
                         (scheherazade--open-url url))))))
    (message "Scheherazade: starting interactive HTML/JS dashboard...")))

;;; ============================================================================
;;; 7. Tabulated Mason Manager UI & `eglot'/`lsp-mode' Auto-Provisioning
;;; ============================================================================

(defvar scheherazade-mason-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "g") #'scheherazade-mason-list)
    (define-key map (kbd "i") #'scheherazade-mason-install-package)
    (define-key map (kbd "u") #'scheherazade-mason-upgrade-package)
    (define-key map (kbd "d") #'scheherazade-mason-uninstall-package)
    (define-key map (kbd "s") #'scheherazade-mason-sync)
    map)
  "Keymap for `scheherazade-mason-mode'.")

(define-derived-mode scheherazade-mason-mode tabulated-list-mode "Sch-Mason"
  "Major mode for inspecting shared Neovim/Emacs Mason LSP packages."
  (setq tabulated-list-format [("Package" 32 t) ("Location" 50 t)])
  (setq tabulated-list-padding 2)
  (tabulated-list-init-header))

;;;###autoload
(defun scheherazade-mason-list ()
  "Open a tabulated list of shared ~/.local/share/nvim/mason LSP packages."
  (interactive)
  (let* ((res (scheherazade--cli-json "mason" "status"))
         (root (or (plist-get res :mason_root) scheherazade-mason-dir))
         (pkgs (plist-get res :installed))
         (buf (get-buffer-create "*scheherazade-mason*")))
    (with-current-buffer buf
      (scheherazade-mason-mode)
      (setq tabulated-list-entries
            (mapcar (lambda (p)
                      (list p (vector p (expand-file-name p (expand-file-name "packages" root)))))
                    pkgs))
      (tabulated-list-print t))
    (pop-to-buffer buf)))

;;;###autoload
(defun scheherazade-mason-sync ()
  "Sync `mason-org/mason-registry' cache with SHA-256 verification."
  (interactive)
  (let ((res (scheherazade--cli-json "mason" "sync")))
    (message "Scheherazade Mason synced %s packages." (plist-get res :synced_packages))))

;;;###autoload
(defun scheherazade-mason-install-package (pkg)
  "Install Mason package PKG into shared ~/.local/share/nvim/mason."
  (interactive "sMason package name: ")
  (message "Scheherazade: installing %s..." pkg)
  (scheherazade--cli-json "mason" "ensure" pkg)
  (scheherazade-setup-mason-path)
  (message "Scheherazade: installed %s and refreshed exec-path." pkg))

;;;###autoload
(defun scheherazade-mason-uninstall-package (pkg)
  "Uninstall Mason package PKG from shared ~/.local/share/nvim/mason."
  (interactive
   (list (or (tabulated-list-get-id)
             (read-string "Uninstall Mason package: "))))
  (let ((res (scheherazade--cli-json "mason" "uninstall" pkg)))
    (if (eq (plist-get res :removed) t)
        (message "Scheherazade: uninstalled %s." pkg)
      (message "Scheherazade: package %s was not installed." pkg)))
  (when (eq major-mode 'scheherazade-mason-mode)
    (scheherazade-mason-list)))

;;;###autoload
(defun scheherazade-mason-upgrade-package (pkg)
  "Refresh Mason registry and upgrade PKG to latest version."
  (interactive
   (list (or (tabulated-list-get-id)
             (read-string "Upgrade Mason package: "))))
  (message "Scheherazade: upgrading %s..." pkg)
  (scheherazade--cli-json "mason" "upgrade" pkg)
  (scheherazade-setup-mason-path)
  (message "Scheherazade: upgraded %s." pkg)
  (when (eq major-mode 'scheherazade-mason-mode)
    (scheherazade-mason-list)))

;;;###autoload
(defun scheherazade-mason-ensure-async (packages &optional callback)
  "Asynchronously ensure PACKAGES are installed via `scheherazade mason ensure'.
Refreshes `exec-path' and invokes CALLBACK with (OK) when finished.
Drop-in replacement for `mason.el' auto-install hooks."
  (let* ((pkgs (if (listp packages) packages (list packages)))
         (bin (scheherazade-ensure-binary))
         (buf (get-buffer-create " *scheherazade-mason-ensure*")))
    (make-process
     :name (format "scheherazade-mason-ensure-%s" (string-join pkgs ","))
     :buffer buf
     :command (append (list bin "mason" "ensure") pkgs)
     :noquery t
     :sentinel
     (lambda (proc _event)
       (when (memq (process-status proc) '(exit signal))
         (let ((ok (and (eq (process-status proc) 'exit)
                        (zerop (process-exit-status proc)))))
           (when ok (scheherazade-setup-mason-path))
           (when (functionp callback)
             (funcall callback ok))))))))

;;;###autoload
(defun scheherazade-lsp-gateway-contact (backends &optional method-routes project-root)
  "Build an Eglot stdio contact command using `scheherazade lsp-gateway'.
BACKENDS is a list of (NAME PROGRAM ARG...) specs (same shape as `lsp-mux').
METHOD-ROUTES is an optional alist of (METHOD . (BACKEND-NAMES...)).
Passes each backend via `--backend-json' to preserve args with spaces.
Automatically syncs the SQLite code index on `textDocument/didSave'."
  (let* ((bin (scheherazade-ensure-binary))
         (root (or project-root (scheherazade--project-root)))
         (args (list bin "--project" root "lsp-gateway")))
    (dolist (b backends)
      (setq args (append args (list "--backend-json" (json-serialize (vconcat b))))))
    (dolist (r method-routes)
      (let ((method (car r))
            (targets (mapconcat #'identity (cdr r) ",")))
        (setq args (append args (list "--route" (format "%s=%s" method targets))))))
    args))

;;;###autoload
(defun scheherazade-treesit-status ()
  "Display installed Emacs Tree-sitter grammars managed by Scheherazade."
  (interactive)
  (let* ((dir (scheherazade--treesit-dir))
         (res (scheherazade--cli-json "treesit" "status" "--dir" dir))
         (installed (plist-get res :installed))
         (catalog (plist-get res :catalog))
         (names (mapcar (lambda (g) (plist-get g :lang)) installed)))
    (message "Scheherazade treesit (%s): %d/%d installed [%s]"
             dir (length names) (length catalog) (string-join names ", "))))

;;;###autoload
(defun scheherazade-treesit-ensure-async (langs &optional callback)
  "Asynchronously compile/install Tree-sitter grammar(s) LANGS into Emacs.
Installs into `tree-sitter/' under `user-emacs-directory' and calls CALLBACK."
  (interactive
   (list (split-string (read-string "Tree-sitter language(s) (space-separated): ")
                       nil t)))
  (let* ((lang-list (if (listp langs) langs (list langs)))
         (bin (scheherazade-ensure-binary))
         (dir (scheherazade--treesit-dir))
         (buf (get-buffer-create " *scheherazade-treesit-ensure*")))
    (message "Scheherazade: ensuring tree-sitter grammar(s) %s..."
             (string-join lang-list ", "))
    (make-process
     :name (format "scheherazade-treesit-%s" (string-join lang-list ","))
     :buffer buf
     :command (append (list bin "treesit" "ensure" "--dir" dir) lang-list)
     :noquery t
     :sentinel
     (lambda (proc _event)
       (when (memq (process-status proc) '(exit signal))
         (let ((ok (and (eq (process-status proc) 'exit)
                        (zerop (process-exit-status proc)))))
           (message "Scheherazade: tree-sitter %s %s"
                    (string-join lang-list ", ")
                    (if ok "ready" "failed (see *scheherazade-treesit-ensure*)"))
           (when (functionp callback)
             (funcall callback ok))))))))

;;;###autoload
(defun scheherazade-treesit-ensure-all-async (&optional callback)
  "Asynchronously install all built-in catalog Tree-sitter grammars into Emacs."
  (interactive)
  (let* ((bin (scheherazade-ensure-binary))
         (dir (scheherazade--treesit-dir))
         (buf (get-buffer-create " *scheherazade-treesit-ensure*")))
    (message "Scheherazade: ensuring all catalog tree-sitter grammars into %s..." dir)
    (make-process
     :name "scheherazade-treesit-all"
     :buffer buf
     :command (list bin "treesit" "ensure" "--all" "--dir" dir)
     :noquery t
     :sentinel
     (lambda (proc _event)
       (when (memq (process-status proc) '(exit signal))
         (let ((ok (and (eq (process-status proc) 'exit)
                        (zerop (process-exit-status proc)))))
           (message "Scheherazade: tree-sitter --all %s"
                    (if ok "completed" "finished with errors (see *scheherazade-treesit-ensure*)"))
           (when (functionp callback)
             (funcall callback ok))))))))

;;;###autoload
(defun scheherazade-treesit-ensure-custom-async (lang repo &optional rev subdir callback)
  "Asynchronously compile/install custom Tree-sitter grammar LANG from REPO.
Optional REV pins a git branch/tag/commit and SUBDIR sets the `parser.c' path."
  (interactive
   (list (read-string "Tree-sitter language name: ")
         (read-string "Git repository URL: ")
         (let ((r (read-string "Git rev/branch (optional): ")))
           (unless (string-empty-p r) r))
         (let ((s (read-string "Source subdir (default src): ")))
           (unless (string-empty-p s) s))))
  (let* ((bin (scheherazade-ensure-binary))
         (dir (scheherazade--treesit-dir))
         (buf (get-buffer-create " *scheherazade-treesit-ensure*"))
         (cmd (append (list bin "treesit" "ensure" "--force" "--dir" dir "--repo" repo)
                      (when rev (list "--rev" rev))
                      (when subdir (list "--subdir" subdir))
                      (list lang))))
    (message "Scheherazade: ensuring custom tree-sitter grammar %s from %s..." lang repo)
    (make-process
     :name (format "scheherazade-treesit-%s" lang)
     :buffer buf
     :command cmd
     :noquery t
     :sentinel
     (lambda (proc _event)
       (when (memq (process-status proc) '(exit signal))
         (let ((ok (and (eq (process-status proc) 'exit)
                        (zerop (process-exit-status proc)))))
           (message "Scheherazade: custom tree-sitter %s %s"
                    lang (if ok "ready" "failed (see *scheherazade-treesit-ensure*)"))
           (when (functionp callback)
             (funcall callback ok))))))))

;;;###autoload
(defun scheherazade-treesit-remove (lang)
  "Remove installed Tree-sitter grammar LANG from `user-emacs-directory'."
  (interactive "sRemove tree-sitter language: ")
  (let* ((dir (scheherazade--treesit-dir))
         (res (scheherazade--cli-json "treesit" "remove" "--dir" dir lang)))
    (if (eq (plist-get res :removed) t)
        (message "Scheherazade: removed tree-sitter grammar %s." lang)
      (message "Scheherazade: tree-sitter grammar %s was not installed." lang))))

;;;###autoload
(defun scheherazade-ensure-lsp-for-buffer ()
  "Auto-install the Mason LSP for current `major-mode' and start eglot/lsp."
  (interactive)
  (let ((pkg (alist-get major-mode scheherazade-mode-lsp-map)))
    (unless pkg
      (user-error "No Mason LSP mapping configured for %s" major-mode))
    (scheherazade-mason-install-package pkg)
    (cond
     ((fboundp 'eglot-ensure) (eglot-ensure))
     ((fboundp 'lsp) (lsp)))))

;;; ============================================================================
;;; 8. `transient' Command Hub, `embark' Actions & Global Minor Mode
;;; ============================================================================

;;;###autoload
(defun scheherazade-menu ()
  "Open the unified Scheherazade command hub (`transient' if available)."
  (interactive)
  (if (require 'transient nil t)
      (progn
        (eval
         '(transient-define-prefix scheherazade--transient-hub ()
            "Scheherazade Command Hub"
            [["Search & Graph"
              ("s" "Search symbols" scheherazade-search-symbol)
              ("d" "Search docs (PDF/HWP/Org)" scheherazade-search-docs)
              ("m" "Magit blast-radius report" scheherazade-magit-impact)
              ("g" "Interactive HTML/JS dashboard" scheherazade-dashboard)]
             ["AI Context & Build"
              ("p" "Pin region to AI" scheherazade-pin-region)
              ("c" "Clear AI pins" scheherazade-clear-pins)
              ("l" "Slim *compilation* log" scheherazade-slim-compilation)
              ("a" "Approve active ediff" scheherazade-ediff-approve)
              ("r" "Reject active ediff" scheherazade-ediff-reject)]
             ["Mason & Binary"
              ("M" "Mason package list" scheherazade-mason-list)
              ("T" "Tree-sitter grammar status" scheherazade-treesit-status)
              ("L" "Ensure LSP for buffer" scheherazade-ensure-lsp-for-buffer)
              ("B" "Install/upgrade binary" scheherazade-install-binary)
              ("C" "Auto-connect project socket" scheherazade-auto-connect-project)]]))
        (call-interactively 'scheherazade--transient-hub))
    (call-interactively #'scheherazade-search-symbol)))

;;;###autoload
(defun scheherazade-embark-setup ()
  "Register Scheherazade symbol actions when `embark' is installed."
  (interactive)
  (when (boundp 'embark-keymap-alist)
    (let ((map (make-sparse-keymap)))
      (define-key map (kbd "i") #'scheherazade-magit-impact)
      (define-key map (kbd "g") #'scheherazade-dashboard)
      (add-to-list 'embark-keymap-alist (cons 'scheherazade-symbol map)))))

(defun scheherazade--mode-line ()
  "Return compact mode-line status indicator for Scheherazade."
  (if (scheherazade--connected-p) " [Sch:✓]" " [Sch:○]"))

(defun scheherazade--on-window-buffer-change (_win)
  "Hook run on window buffer switch to auto-connect project socket."
  (when (and scheherazade-auto-connect (buffer-file-name))
    (scheherazade-auto-connect-project)))

;;;###autoload
(define-minor-mode scheherazade-mode
  "Global minor mode integrating Emacs with Scheherazade Rust MCP."
  :global t
  :lighter (:eval (scheherazade--mode-line))
  (if scheherazade-mode
      (progn
        (scheherazade-setup-mason-path)
        (unless (getenv "SCHEHERAZADE_TREESIT_DIR")
          (setenv "SCHEHERAZADE_TREESIT_DIR"
                  (expand-file-name "tree-sitter" user-emacs-directory)))
        (add-hook 'window-buffer-change-functions
                  #'scheherazade--on-window-buffer-change)
        (add-hook 'prog-mode-hook #'scheherazade-enable-xref)
        (scheherazade-auto-connect-project))
    (when (timerp scheherazade--idle-timer)
      (cancel-timer scheherazade--idle-timer))
    (when (scheherazade--connected-p)
      (delete-process scheherazade--process))
    (setq scheherazade--current-socket nil)
    (remove-hook 'window-buffer-change-functions
                 #'scheherazade--on-window-buffer-change)
    (remove-hook 'prog-mode-hook #'scheherazade-enable-xref)))

(provide 'scheherazade)
;;; scheherazade.el ends here
