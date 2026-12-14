;;; scheherazade.el --- Bidirectional Emacs bridge for Scheherazade MCP -*- lexical-binding: t; -*-

;; Author: Tim Lee <hwiorn@gmail.com>
;; Version: 0.1.1
;; Package-Requires: ((emacs "29.1"))
;; Keywords: tools, lsp, mcp, ediff

;;; Commentary:
;; Connects Emacs to the Scheherazade Rust MCP server over a local Unix Domain
;; Socket (JSON-RPC 2.0 NDJSON), shares the Neovim/Emacs Mason `bin/` directory
;; via `exec-path` and `PATH`, pushes live buffer/cursor/region context, and
;; handles interactive `ediff` review callbacks.

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'ediff)
(require 'url)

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

(defvar scheherazade--process nil
  "Active Unix Domain Socket process connected to Scheherazade.")

(defvar scheherazade--active-review-id nil
  "Current ediff review ID awaiting user approval/rejection.")

(defvar scheherazade--active-proposed-buffer nil
  "Buffer containing the proposed content for active ediff review.")

;;;###autoload
(defun scheherazade-setup-mason-path ()
  "Prepend shared Mason `bin/' directory to `exec-path' and `PATH'."
  (interactive)
  (let ((bin-dir (expand-file-name "bin" scheherazade-mason-dir)))
    (when (file-directory-p bin-dir)
      (add-to-list 'exec-path bin-dir)
      (unless (string-match-p (regexp-quote bin-dir) (or (getenv "PATH") ""))
        (setenv "PATH" (concat bin-dir path-separator (or (getenv "PATH") "")))))))

(defun scheherazade--send-rpc (method params)
  "Send a JSON-RPC 2.0 notification METHOD with PARAMS over Unix Socket."
  (when (and scheherazade--process (process-live-p scheherazade--process))
    (let ((payload (json-serialize `(:jsonrpc "2.0" :method ,method :params ,params))))
      (process-send-string scheherazade--process (concat payload "\n")))))

(defun scheherazade-push-context ()
  "Push current buffer, cursor line/col, and active region to Scheherazade."
  (when (and scheherazade--process (process-live-p scheherazade--process))
    (let* ((file (buffer-file-name))
           (region (when (use-region-p)
                     (buffer-substring-no-properties (region-beginning) (region-end))))
           (open (cl-remove-if-not #'identity
                                   (mapcar #'buffer-file-name (buffer-list)))))
      (scheherazade--send-rpc
       "context/update"
       `(:connected t
         :current_file ,(or file :null)
         :line ,(line-number-at-pos)
         :column ,(current-column)
         :selected_region ,(or region :null)
         :open_buffers ,(vconcat open))))))

(defun scheherazade-ediff-approve ()
  "Approve the active Scheherazade ediff review and send final buffer content."
  (interactive)
  (when scheherazade--active-review-id
    (let ((final (when (buffer-live-p scheherazade--active-proposed-buffer)
                   (with-current-buffer scheherazade--active-proposed-buffer
                     (buffer-substring-no-properties (point-min) (point-max))))))
      (scheherazade--send-rpc
       "ediff/decision"
       `(:review_id ,scheherazade--active-review-id
         :status "approved"
         :final_content ,(or final :null)))
      (setq scheherazade--active-review-id nil)
      (message "Scheherazade: ediff review approved."))))

(defun scheherazade-ediff-reject ()
  "Reject the active Scheherazade ediff review."
  (interactive)
  (when scheherazade--active-review-id
    (scheherazade--send-rpc
     "ediff/decision"
     `(:review_id ,scheherazade--active-review-id
       :status "rejected"
       :final_content :null))
    (setq scheherazade--active-review-id nil)
    (message "Scheherazade: ediff review rejected.")))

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
             (recenter)))
          ("emacs/ediff"
           (let ((review-id (plist-get params :review_id))
                 (orig (plist-get params :file_path))
                 (prop (plist-get params :proposed_file_path)))
             (setq scheherazade--active-review-id review-id)
             (setq scheherazade--active-proposed-buffer (find-file-noselect prop))
             (ediff-files orig prop)
             (message "Scheherazade ediff [%s]: M-x scheherazade-ediff-approve / reject" review-id)))))
    (error (message "Scheherazade RPC parse error: %s" err))))

;;;###autoload
(defun scheherazade-connect (socket-path)
  "Connect to Scheherazade Unix Domain Socket at SOCKET-PATH."
  (interactive "fScheherazade socket path: ")
  (scheherazade-setup-mason-path)
  (when (and scheherazade--process (process-live-p scheherazade--process))
    (delete-process scheherazade--process))
  (setq scheherazade--process
        (make-network-process
         :name "scheherazade-ipc"
         :family 'local
         :service socket-path
         :coding 'utf-8
         :filter (lambda (_proc chunk)
                   (dolist (line (split-string chunk "\n" t))
                     (scheherazade--handle-rpc-line line)))))
  (add-hook 'post-command-hook #'scheherazade-push-context)
  (scheherazade-push-context)
  (message "Scheherazade connected to %s" socket-path))

(defun scheherazade--detect-target ()
  "Return the release target triple for the current OS and CPU architecture."
  (let ((arch (car (split-string system-configuration "-"))))
    (cond
     ((and (eq system-type 'darwin) (member arch '("aarch64" "arm64")))
      "aarch64-apple-darwin")
     ((and (eq system-type 'darwin) (string= arch "x86_64"))
      "x86_64-apple-darwin")
     ((and (eq system-type 'gnu/linux) (string= arch "x86_64"))
      "x86_64-unknown-linux-gnu")
     (t
      (user-error "Unsupported platform (%s / %s); build from source with cargo"
                  system-type system-configuration)))))

(defun scheherazade--http-get-string (url)
  "Fetch URL synchronously and return the HTTP response body as a string."
  (let* ((url-user-agent "scheherazade-elisp/0.1.1")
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
  "Verify ARCHIVE-FILE SHA-256 against SUMS-URL for ARCHIVE-NAME when available."
  (condition-case nil
      (let* ((sums (scheherazade--http-get-string sums-url))
             (expected
              (cl-loop for line in (split-string sums "\n" t)
                       for parts = (split-string line)
                       when (and (>= (length parts) 2)
                                 (string= (cadr parts) archive-name))
                       return (car parts))))
        (when expected
          (let ((actual (with-temp-buffer
                          (set-buffer-multibyte nil)
                          (insert-file-contents-literally archive-file)
                          (secure-hash 'sha256 (current-buffer)))))
            (unless (string= (downcase expected) (downcase actual))
              (error "Scheherazade: SHA-256 mismatch for %s (expected %s, got %s)"
                     archive-name expected actual)))))
    (error nil)))

;;;###autoload
(defun scheherazade-install-binary (&optional version)
  "Download and install the Scheherazade release binary into `scheherazade-install-dir'.
When VERSION is nil or empty (or \"latest\"), fetches the latest GitHub Release.
Verifies SHA-256 against SHA256SUMS.txt, extracts the binary, updates
`scheherazade-binary', and adds `scheherazade-install-dir' to `exec-path'."
  (interactive
   (list (let ((v (read-string "Scheherazade release tag (blank for latest): ")))
           (unless (string-empty-p (string-trim v)) (string-trim v)))))
  (let* ((target (scheherazade--detect-target))
         (tag (if (or (null version) (string-empty-p version) (string= version "latest"))
                  (scheherazade--latest-release-tag)
                version))
         (pkg-name (format "scheherazade-%s-%s" tag target))
         (archive-name (concat pkg-name ".tar.gz"))
         (base-url (format "https://github.com/%s/releases/download/%s"
                           scheherazade-github-repo tag))
         (archive-url (format "%s/%s" base-url archive-name))
         (sums-url (format "%s/SHA256SUMS.txt" base-url))
         (tmp-dir (make-temp-file "scheherazade-dl-" t))
         (archive-file (expand-file-name archive-name tmp-dir))
         (dest-bin (expand-file-name "scheherazade" scheherazade-install-dir)))
    (unwind-protect
        (progn
          (message "Scheherazade: downloading %s..." archive-url)
          (url-copy-file archive-url archive-file t)
          (scheherazade--verify-sha256 archive-file sums-url archive-name)
          (unless (zerop (call-process "tar" nil nil nil "-xzf" archive-file "-C" tmp-dir))
            (error "Scheherazade: failed to extract %s" archive-file))
          (let ((extracted-bin (expand-file-name "scheherazade"
                                                 (expand-file-name pkg-name tmp-dir))))
            (unless (file-exists-p extracted-bin)
              (error "Scheherazade: binary not found in archive at %s" extracted-bin))
            (make-directory scheherazade-install-dir t)
            (copy-file extracted-bin dest-bin t)
            (set-file-modes dest-bin #o755)
            (setq scheherazade-binary dest-bin)
            (add-to-list 'exec-path scheherazade-install-dir)
            (message "Scheherazade %s installed to %s" tag dest-bin)
            dest-bin))
      (when (file-directory-p tmp-dir)
        (delete-directory tmp-dir t)))))

;;;###autoload
(defun scheherazade-ensure-binary ()
  "Ensure the `scheherazade' binary is available, downloading the latest release if missing."
  (interactive)
  (or (executable-find scheherazade-binary)
      (let ((local-bin (expand-file-name "scheherazade" scheherazade-install-dir)))
        (when (file-executable-p local-bin)
          (setq scheherazade-binary local-bin)
          local-bin))
      (scheherazade-install-binary)))

;;;###autoload
(defun scheherazade-dashboard ()
  "Launch Scheherazade on-demand interactive HTML/JS dashboard."
  (interactive)
  (let ((bin (scheherazade-ensure-binary))
        (buf (get-buffer-create "*scheherazade-dashboard*")))
    (start-process "scheherazade-dashboard" buf bin "dashboard")
    (display-buffer buf)))

(provide 'scheherazade)
;;; scheherazade.el ends here
