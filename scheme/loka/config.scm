;; loka -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;;; Commentary:
;;
;; The lock screen's own settings language.
;;
;; A lock screen reads its own configuration; it does not ask a shell to
;; evaluate one for it.  A settings file is Scheme that imports this module and
;; says how the lock should look:
;;
;;   (use-modules (loka config))
;;
;;   (loka! #:message "Locked"
;;          #:prompt "Enter the passphrase"
;;          #:background "#07090d"
;;          #:panel "#12161d"
;;          #:clock-format "%H:%M:%S"
;;          #:clock-size 88)
;;
;; `loka!' changes only the options it names and answers the settings it
;; resolved; `loka-settings' is the accessor the Rust reader asks for.  Both
;; return the alist `(loka theme)' builds, so this page is a language over the
;; theme rather than a second copy of it: no key is added here that
;; `scheme/loka/theme.scm' cannot name, the defaults stay in that module, and an
;; option this page does not describe is ignored rather than refused.
;;
;; Every option is `#f' when unset, which means "keep the default"; the keys a
;; settings file may name are the ones `(loka theme)' documents:
;;
;;   message              the line a monitor that is not the primary one shows
;;                        (the theme calls it `locked-message')
;;   prompt               the line above the password entry
;;   background           the colour behind every monitor's surface
;;   panel                the colour of the centred panel
;;   foreground           the clock, date, prompt and message colour
;;   error-color          "Incorrect password." and the other refusals
;;   clock-format         a strftime(3) format for the clock
;;   date-format          a strftime(3) format for the date
;;   clock-size           clock font size, in pixels
;;   date-size            date font size, in pixels
;;   panel-radius         panel corner radius, in pixels
;;   panel-padding        space inside the panel, in pixels
;;   entry-width          the password entry's minimum width, in pixels
;;   extra-css            CSS appended after the generated rules
;;
;; `#:unavailable-message' was removed with the passwordless lock screen.  A
;; file that still names it loads, and the option is ignored like any other
;; unknown one: there is no screen left that needs a line instead of a
;; password.
;;
;; A missing file is not an error: the program draws the module's defaults.  A
;; file that raises is reported and the defaults are used, so a wrong colour
;; never keeps a session unlocked.

;;; Code:

(define-module (loka config)
  #:use-module (loka theme)
  #:export (loka!
            loka-settings))

;; The one option a settings file is expected to spell differently: `#:message'
;; is the lock screen's message, which `(loka theme)' calls `locked-message'.
;; The theme's spelling stays accepted, so a file written against the module
;; directly still lands.
(define %renamed
  '((message . locked-message)))

(define (option-name option)
  "The symbol OPTION is named by, or #f when it names nothing."
  (cond ((keyword? option) (keyword->symbol option))
        ((symbol? option) option)
        ((string? option) (string->symbol option))
        (else #f)))

(define (settings-option option)
  "OPTION as `(loka theme)' names it."
  (let* ((name (option-name option))
         (renamed (and name (assq-ref %renamed name))))
    (if renamed (symbol->keyword renamed) option)))

(define (canonical-options options)
  "Return the flat OPTIONS list with this page's names rewritten."
  (if (or (null? options) (null? (cdr options)))
      options
      (cons (settings-option (car options))
            (cons (cadr options)
                  (canonical-options (cddr options))))))

(define* (loka! #:rest options)
  "Change the lock screen's settings and answer what they resolved to.

Only the options given are changed: an option that is `#f' keeps its default,
and an option this page does not know is ignored rather than refused."
  (apply configure-lock! (canonical-options options))
  (loka-settings))

(define (loka-settings)
  "The settings this lock screen will be drawn with, as an alist.

This is the accessor the Rust side reads: the defaults `(loka theme)' starts
with, with every option a settings file named applied over them."
  (lock-theme))
