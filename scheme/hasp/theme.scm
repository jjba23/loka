;; hasp -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;;; Commentary:
;;
;; The lock screen's theme.  Rust asks this module for `lock-theme', an alist
;; of keys and values, every time a lock screen starts:
;;
;;   background       the colour behind every monitor's surface
;;   panel            the colour of the centred panel
;;   foreground       the clock, date, prompt and message colour
;;   error-color      "Incorrect password." and the other refusals
;;   clock-format     a strftime(3) format for the clock
;;   date-format      a strftime(3) format for the date
;;   clock-size       clock font size, in pixels
;;   date-size        date font size, in pixels
;;   panel-radius     panel corner radius, in pixels
;;   panel-padding    space inside the panel, in pixels
;;   entry-width      the password entry's minimum width, in pixels
;;   prompt           the line above the password entry
;;   locked-message   the line every other monitor shows
;;   unavailable-message  what a lock that cannot check a password says
;;   extra-css        CSS appended after the generated rules
;;
;; The program's own settings file, $XDG_CONFIG_HOME/hasp/settings.scm, imports
;; `(hasp config)', which is a named language over this module:
;;
;;   (use-modules (hasp config))
;;   (hasp! #:background "#07090d"
;;          #:panel "#12161d"
;;          #:clock-size 88
;;          #:clock-format "%H:%M:%S"
;;          #:prompt "Enter the passphrase")
;;
;; `configure-lock!' stays the way a file evaluated *inside* this module
;; changes the look, and the way `(hasp config)' applies a settings file.
;;
;; Values that are not set keep the defaults below, an option this module does
;; not know is ignored rather than refused, and a file that raises is reported
;; and ignored rather than half-applied.

;;; Code:

(define-module (hasp theme)
  ;; The user's file is evaluated into this module with `load'.
  #:declarative? #f
  #:export (configure-lock!
            lock-theme
            reset-lock-theme!))

(define %default-theme
  (list
   (cons 'background "#0c0e12")
   (cons 'panel "#181b22")
   (cons 'foreground "#eef1f7")
   (cons 'error-color "#ff8f8f")
   (cons 'clock-format "%H:%M")
   (cons 'date-format "%A, %d %B")
   (cons 'clock-size 64)
   (cons 'date-size 18)
   (cons 'panel-radius 18)
   (cons 'panel-padding 32)
   (cons 'entry-width 320)
   (cons 'prompt "Enter your password")
   (cons 'locked-message "Locked")
   (cons 'unavailable-message
         "Authentication is unavailable on this machine. Press Enter or click Unlock.")
   (cons 'extra-css "")))

(define (copy-theme theme)
  "Return a shallow copy of THEME, so the defaults stay the defaults."
  (map (lambda (pair) (cons (car pair) (cdr pair))) theme))

(define %theme (copy-theme %default-theme))

(define (set-theme! key value)
  "Set KEY to VALUE in the current theme, adding a key the defaults lack."
  (let ((cell (assq key %theme)))
    (if cell
        (set-cdr! cell value)
        (set! %theme (acons key value %theme)))))

(define* (configure-lock! #:key
                          background
                          panel
                          foreground
                          error-color
                          clock-format
                          date-format
                          clock-size
                          date-size
                          panel-radius
                          panel-padding
                          entry-width
                          prompt
                          locked-message
                          unavailable-message
                          extra-css
                          #:allow-other-keys)
  "Change the lock screen's look.

Only the keys given are changed.  Sizes are pixels and formats are
strftime(3) strings; EXTRA-CSS is appended after the generated stylesheet.
A key this module does not know is ignored, so a newer settings language can
carry an option an older installed module has never heard of."
  (when background (set-theme! 'background background))
  (when panel (set-theme! 'panel panel))
  (when foreground (set-theme! 'foreground foreground))
  (when error-color (set-theme! 'error-color error-color))
  (when clock-format (set-theme! 'clock-format clock-format))
  (when date-format (set-theme! 'date-format date-format))
  (when clock-size (set-theme! 'clock-size clock-size))
  (when date-size (set-theme! 'date-size date-size))
  (when panel-radius (set-theme! 'panel-radius panel-radius))
  (when panel-padding (set-theme! 'panel-padding panel-padding))
  (when entry-width (set-theme! 'entry-width entry-width))
  (when prompt (set-theme! 'prompt prompt))
  (when locked-message (set-theme! 'locked-message locked-message))
  (when unavailable-message (set-theme! 'unavailable-message unavailable-message))
  (when extra-css (set-theme! 'extra-css extra-css))
  %theme)

(define (lock-theme)
  "Return the current lock theme as an alist of symbols and values."
  %theme)

(define (reset-lock-theme!)
  "Forget every `configure-lock!' call and return the defaults."
  (set! %theme (copy-theme %default-theme))
  #t)
