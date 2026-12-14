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

(require 'json)
(require 'ediff)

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

;;;###autoload
(defun scheherazade-dashboard ()
  "Launch Scheherazade on-demand interactive HTML/JS dashboard."
  (interactive)
  (let ((buf (get-buffer-create "*scheherazade-dashboard*")))
    (start-process "scheherazade-dashboard" buf scheherazade-binary "dashboard")
    (display-buffer buf)))

(provide 'scheherazade)
;;; scheherazade.el ends here
