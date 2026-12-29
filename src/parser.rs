use crate::ast::*;
use crate::error::ParseError;
use crate::token::{Spanned, Token, token_to_string};

pub struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Spanned>) -> Self {
        Parser { tokens, pos: 0 }
    }

    // ── Helpers ──────────────────────────────────────────────

    fn peek(&self) -> Token {
        self.tokens[self.pos].token.clone()
    }

    fn peek_at(&self, offset: usize) -> Token {
        let idx = self.pos + offset;
        if idx < self.tokens.len() {
            self.tokens[idx].token.clone()
        } else {
            Token::EOF
        }
    }

    fn span(&self) -> crate::token::Span {
        self.tokens[self.pos].span
    }

    fn advance(&mut self) -> Spanned {
        let s = self.tokens[self.pos].clone();
        self.pos += 1;
        s
    }

    fn is_at_end(&self) -> bool {
        matches!(self.peek(), Token::EOF)
    }

    fn check(&self, expected: &Token) -> bool {
        std::mem::discriminant(&self.tokens[self.pos].token) == std::mem::discriminant(expected)
    }

    fn eat(&mut self, expected: &Token) -> bool {
        if self.check(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token) -> Result<Spanned, ParseError> {
        if self.check(expected) {
            Ok(self.advance())
        } else {
            Err(ParseError::UnexpectedToken {
                expected: format!("{expected:?}"),
                found: self.peek(),
                span: self.span(),
            })
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), ParseError> {
        if matches!(self.peek(), Token::Ident(name) if name == word) {
            self.advance();
            return Ok(());
        }
        Err(ParseError::UnexpectedToken {
            expected: word.into(),
            found: self.peek(),
            span: self.span(),
        })
    }

    fn expect_ident(&mut self) -> Result<String, ParseError> {
        match self.peek() {
            Token::Ident(name) => {
                self.advance();
                Ok(name)
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "identifier".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    fn expect_number(&mut self) -> Result<f64, ParseError> {
        match self.peek() {
            Token::Number(n) => {
                self.advance();
                Ok(n)
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "number".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    /// Skip newlines and standalone comments (collecting comments into a vec).
    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Token::Newline) {
            self.advance();
        }
    }

    /// Skip newlines and return any comments found.
    fn skip_newlines_collecting_comments(&mut self) -> Vec<String> {
        let mut comments = Vec::new();
        loop {
            match self.peek() {
                Token::Newline => {
                    self.advance();
                }
                Token::Comment(text) => {
                    comments.push(text);
                    self.advance();
                }
                _ => break,
            }
        }
        comments
    }

    /// Skip an optional semicolon and/or newlines.
    fn skip_terminator(&mut self) {
        self.eat(&Token::Semicolon);
        self.skip_newlines();
    }

    // ── Program ──────────────────────────────────────────────

    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut statements = Vec::new();
        self.skip_newlines();

        while !self.is_at_end() {
            // Collect any comments as statements
            let comments = self.skip_newlines_collecting_comments();
            for c in comments {
                statements.push(Statement::Comment(c));
            }
            if self.is_at_end() {
                break;
            }
            let statement = self.parse_statement()?;
            statements.push(statement);
            self.skip_terminator();
        }
        Ok(Program { statements })
    }

    // ── Top-Level Statement ─────────────────────────────────

    fn parse_statement(&mut self) -> Result<Statement, ParseError> {
        match self.peek() {
            Token::Comment(text) => {
                self.advance();
                Ok(Statement::Comment(text))
            }
            Token::Track => {
                // Distinguish `track name(...)` from `track.prop = ...`
                if self.peek_at(1) == Token::Dot {
                    self.parse_assignment_starting_with_track()
                } else {
                    self.parse_track_def()
                }
            }
            Token::Const => self.parse_const_decl(),
            Token::Ident(name)
                if name == "when" && matches!(self.peek_at(1), Token::Ident(state) if state == "state") =>
            {
                self.parse_when()
            }
            Token::LBracket | Token::Number(_) | Token::Dot | Token::Slash | Token::StringLit(_) =>
                self.parse_track_statement().map(Statement::Root),
            Token::Ident(_) => self.parse_ident_statement(false),
            _ => Err(ParseError::UnexpectedToken {
                expected: "statement (track, const, identifier, or comment)".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    fn parse_when(&mut self) -> Result<Statement, ParseError> {
        let span_start = self.advance().span.start;
        let key = self.parse_state_key()?;
        let condition = match self.peek() {
            Token::EqEq => {
                self.advance();
                WhenCondition::Equals { key, value: self.parse_when_value()? }
            }
            Token::Neq => {
                self.advance();
                self.expect_word("prev")?;
                self.expect(&Token::LParen)?;
                let span = self.span();
                let previous_key = self.parse_state_key()?;
                if key != previous_key {
                    return Err(ParseError::UnexpectedToken {
                        expected: format!("state.{key}"),
                        found: Token::Ident(format!("state.{previous_key}")),
                        span,
                    });
                }
                self.expect(&Token::RParen)?;
                WhenCondition::Changed { key }
            }
            Token::Ident(word) if word == "in" => {
                self.advance();
                self.expect(&Token::LBracket)?;
                let values = self.parse_expression_list(&Token::RBracket, Self::parse_when_value)?;
                self.expect(&Token::RBracket)?;
                WhenCondition::In { key, values }
            }
            _ => return Err(ParseError::UnexpectedToken {
                expected: "==, != prev(state.key), or in [...]".into(),
                found: self.peek(),
                span: self.span(),
            }),
        };
        self.expect(&Token::Arrow)?;
        let action = if matches!(self.peek(), Token::Ident(word) if word == "continue") {
            self.advance();
            WhenAction::Continue
        } else {
            self.expect_word("playSong")?;
            self.expect(&Token::LParen)?;
            let value = self.parse_when_value()?;
            self.expect(&Token::RParen)?;
            WhenAction::PlaySong(value)
        };
        let span_end = self.tokens[self.pos - 1].span.end;
        Ok(Statement::When { rule: WhenRule { condition, action }, span_start, span_end })
    }

    fn parse_state_key(&mut self) -> Result<String, ParseError> {
        self.expect_word("state")?;
        self.expect(&Token::Dot)?;
        self.expect_ident()
    }

    fn parse_when_value(&mut self) -> Result<WhenValue, ParseError> {
        match self.peek() {
            Token::Ident(word) if word == "state" => self.parse_state_key().map(WhenValue::StateKey),
            Token::Ident(word) if matches!(word.as_str(), "true" | "false") => {
                self.advance();
                Ok(WhenValue::Literal(StateValue::Bool(word == "true")))
            }
            Token::StringLit(text) => {
                self.advance();
                Ok(WhenValue::Literal(StateValue::Text(text)))
            }
            Token::Number(_) | Token::Minus => {
                let span = self.span();
                let sign = if self.eat(&Token::Minus) { -1.0 } else { 1.0 };
                let value = self.expect_number()? * sign;
                if !value.is_finite() {
                    return Err(ParseError::UnexpectedToken {
                        expected: "a finite number".into(),
                        found: Token::Number(value),
                        span,
                    });
                }
                Ok(WhenValue::Literal(StateValue::Number(value)))
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "number, string, boolean, or state.key".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    // ── Track Definition ────────────────────────────────────

    fn parse_track_def(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::Track)?;
        let name = self.expect_ident()?;
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        if !self.check(&Token::RParen) {
            loop {
                let parameter = self.expect_ident()?;
                if self.eat(&Token::Eq) {
                    defaults.push((parameter.clone(), self.parse_expr()?));
                }
                params.push(parameter);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(&Token::RParen)?;
        self.expect(&Token::LBrace)?;
        let body_start = self.tokens[self.pos - 1].span.end;
        let body = self.parse_track_body()?;
        self.expect(&Token::RBrace)?;
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
        Ok(Statement::TrackDef { name, params, defaults, body, body_start, span_start: start_span, span_end: end_span })
    }

    // ── Track Body ──────────────────────────────────────────

    fn parse_track_body(&mut self) -> Result<Vec<TrackStatement>, ParseError> {
        let mut stmts = Vec::new();
        self.skip_newlines();

        while !self.check(&Token::RBrace) && !self.is_at_end() {
            let comments = self.skip_newlines_collecting_comments();
            for c in comments {
                stmts.push(TrackStatement::Comment(c));
            }
            if self.check(&Token::RBrace) || self.is_at_end() {
                break;
            }
            stmts.push(self.parse_track_statement()?);
            // Consume optional semicolons and newlines between statements
            self.eat(&Token::Semicolon);
            self.skip_newlines();
        }
        Ok(stmts)
    }

    fn parse_track_statement(&mut self) -> Result<TrackStatement, ParseError> {
        match self.peek() {
            Token::Comment(text) => {
                self.advance();
                Ok(TrackStatement::Comment(text))
            }
            Token::LBracket => self.parse_chord(),
            Token::StringLit(text) => {
                let span_start = self.span().start;
                self.advance();
                let pitch = self.parse_transpose()?;
                let (velocity, audible_duration) = self.parse_modifiers()?;
                let step_duration = self.try_parse_duration()?;
                let span_end = self.tokens[self.pos - 1].span.end;
                Ok(TrackStatement::SpokenOrSung {
                    text, pitch, velocity, audible_duration, step_duration, span_start, span_end,
                })
            }
            Token::Number(_) | Token::Slash => {
                // Standalone number = rest
                let start_span = self.span().start;
                let dur = self.parse_duration_expr()?;
                let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
                Ok(TrackStatement::Rest { duration: dur, span_start: start_span, span_end: end_span })
            }
            Token::Track => {
                // `track.property = value`
                self.parse_track_body_assignment()
            }
            Token::For => self.parse_for_loop(),
            Token::Ident(_) => self.parse_ident_statement_in_track(),
            Token::Dot => {
                // Dot shorthand as a rest: `.` or `..`
                let start_span = self.span().start;
                let dur = self.parse_duration_expr()?;
                let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
                Ok(TrackStatement::Rest { duration: dur, span_start: start_span, span_end: end_span })
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "track statement (note, chord, rest, assignment, or for loop)".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    pub(crate) fn standalone_duration(source: &str) -> Option<DurationExpr> {
        let tokens = crate::lexer::Lexer::new(source).tokenize().ok()?;
        let mut parser = Self::new(tokens);
        if let TrackStatement::Rest { duration, .. } = parser.parse_track_statement().ok()? {
            if parser.is_at_end() {
                return Some(duration);
            }
        }
        None
    }

    // ── Ident-leading statement (note event or track call) ──

    fn parse_ident_statement(&mut self, _in_track: bool) -> Result<Statement, ParseError> {
        let start_span = self.span().start;
        let name = self.expect_ident()?;

        // Check for assignment: `name.prop = value` or `name = value`
        if self.check(&Token::Dot) && self.assignment_follows() {
            let target = self.parse_dotted_ident_rest(name)?;
            self.expect(&Token::Eq)?;
            let value = self.parse_expr()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            return Ok(Statement::Assignment { target, value, span_start: start_span, span_end: end_span });
        }
        if self.check(&Token::Eq) {
            self.advance();
            let value = self.parse_expr()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            return Ok(Statement::Assignment {
                target: name,
                value,
                span_start: start_span,
                span_end: end_span,
            });
        }

        // Parse optional modifiers: *vel @dur
        let (velocity, play_duration) = self.parse_modifiers()?;

        if self.check(&Token::LParen) {
            // Track call
            self.advance();
            let args = self.parse_call_args()?;
            self.expect(&Token::RParen)?;
            let transpose = self.parse_transpose()?;
            let transpose_end = transpose.as_ref().map(|_| self.tokens[self.pos - 1].span.end);
            let step = self.try_parse_duration()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            Ok(Statement::TrackCall {
                name,
                velocity,
                play_duration,
                args,
                transpose,
                transpose_end,
                step,
                span_start: start_span,
                span_end: end_span,
            })
        } else if crate::dsp::engine::note_to_midi(&name).is_some() {
            let transpose = self.parse_transpose()?;
            let step_duration = self.try_parse_duration()?;
            let span_end = self.tokens[self.pos - 1].span.end;
            Ok(Statement::Root(TrackStatement::NoteEvent {
                pitch: name, velocity, audible_duration: play_duration, step_duration, transpose,
                span_start: start_span, span_end,
            }))
        } else {
            Err(ParseError::UnexpectedToken {
                expected: "( for track call, or = for assignment".into(),
                found: self.peek(),
                span: self.span(),
            })
        }
    }

    fn parse_ident_statement_in_track(&mut self) -> Result<TrackStatement, ParseError> {
        let start_span = self.span().start;
        let name = self.expect_ident()?;

        // Check for assignment: `name.prop = value` or `name = value`
        // A dot before another note can be a step duration. Require an assignment
        // operator before interpreting the dotted name as a property.
        if self.check(&Token::Dot) && self.assignment_follows() {
            let target = self.parse_dotted_ident_rest(name)?;
            self.expect(&Token::Eq)?;
            let value = self.parse_expr()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            return Ok(TrackStatement::Assignment { target, value, span_start: start_span, span_end: end_span });
        }
        if self.check(&Token::Eq) {
            self.advance();
            let value = self.parse_expr()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            return Ok(TrackStatement::Assignment {
                target: name,
                value,
                span_start: start_span,
                span_end: end_span,
            });
        }

        // Parse optional modifiers: *vel @dur
        let (velocity, play_duration) = self.parse_modifiers()?;

        if self.check(&Token::LParen) {
            // Track call inside a track
            self.advance();
            let args = self.parse_call_args()?;
            self.expect(&Token::RParen)?;
            let transpose = self.parse_transpose()?;
            let transpose_end = transpose.as_ref().map(|_| self.tokens[self.pos - 1].span.end);
            let step = self.try_parse_duration()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            Ok(TrackStatement::TrackCall {
                name,
                velocity,
                play_duration,
                args,
                transpose,
                transpose_end,
                step,
                span_start: start_span,
                span_end: end_span,
            })
        } else {
            // Note event: pitch was `name`, parse optional step duration
            let transpose = self.parse_transpose()?;
            let step = self.try_parse_duration()?;
            let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
            Ok(TrackStatement::NoteEvent {
                pitch: name,
                velocity,
                audible_duration: play_duration,
                step_duration: step,
                transpose,
                span_start: start_span,
                span_end: end_span,
            })
        }
    }

    fn assignment_follows(&self) -> bool {
        let mut offset = 0;
        while self.peek_at(offset) == Token::Dot && matches!(self.peek_at(offset + 1), Token::Ident(_)) {
            offset += 2;
        }
        self.peek_at(offset) == Token::Eq
    }

    fn parse_dotted_ident_rest(&mut self, first: String) -> Result<String, ParseError> {
        let mut result = first;
        while self.eat(&Token::Dot) {
            let part = self.expect_ident()?;
            result.push('.');
            result.push_str(&part);
        }
        Ok(result)
    }

    // ── Assignment starting with `track` keyword ────────────

    fn parse_assignment_starting_with_track(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::Track)?; // consume `track`
        let target = self.parse_dotted_ident_rest("track".to_string())?;
        self.expect(&Token::Eq)?;
        let value = self.parse_expr()?;
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
        Ok(Statement::Assignment { target, value, span_start: start_span, span_end: end_span })
    }

    fn parse_track_body_assignment(&mut self) -> Result<TrackStatement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::Track)?;
        let target = self.parse_dotted_ident_rest("track".to_string())?;
        let value = if target == "track.effects.push" && self.eat(&Token::LParen) {
            let value = self.parse_expr()?;
            self.expect(&Token::RParen)?;
            value
        } else {
            self.expect(&Token::Eq)?;
            self.parse_expr()?
        };
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
        Ok(TrackStatement::Assignment { target, value, span_start: start_span, span_end: end_span })
    }

    // ── Const Declaration ───────────────────────────────────

    fn parse_const_decl(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::Const)?;
        let name = self.expect_ident()?;
        self.expect(&Token::Eq)?;
        let value = self.parse_expr()?;
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;
        Ok(Statement::ConstDecl { name, value, span_start: start_span, span_end: end_span })
    }

    // ── Chord ───────────────────────────────────────────────

    fn parse_chord(&mut self) -> Result<TrackStatement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::LBracket)?;
        let mut notes = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::RBracket) {
            notes.push(self.parse_chord_note()?);
            self.skip_newlines();
            if self.eat(&Token::Comma) {
                self.skip_newlines();
                if self.check(&Token::RBracket) {
                    return Err(ParseError::UnexpectedToken {
                        expected: "a chord note after the comma".into(),
                        found: self.peek(),
                        span: self.span(),
                    });
                }
            }
        }
        self.expect(&Token::RBracket)?;

        // Parse optional modifiers on the whole chord
        let (velocity, audible_duration) = self.parse_modifiers()?;
        let transpose = self.parse_transpose()?;
        let step_duration = self.try_parse_duration()?;
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;

        Ok(TrackStatement::Chord {
            notes,
            velocity,
            audible_duration,
            step_duration,
            transpose,
            span_start: start_span,
            span_end: end_span,
        })
    }

    fn parse_chord_note(&mut self) -> Result<ChordNote, ParseError> {
        let span_start = self.span().start;
        let pitch = self.expect_ident()?;
        let (velocity, audible_duration) = self.parse_modifiers()?;
        Ok(ChordNote {
            pitch,
            velocity,
            audible_duration,
            span_start,
            span_end: self.tokens[self.pos - 1].span.end,
        })
    }

    // ── For Loop ────────────────────────────────────────────

    fn parse_for_loop(&mut self) -> Result<TrackStatement, ParseError> {
        let start_span = self.span().start;
        self.expect(&Token::For)?;
        self.expect(&Token::LParen)?;

        // Collect three parts separated by semicolons (as opaque strings)
        let init = self.collect_tokens_until(&Token::Semicolon)?;
        self.expect(&Token::Semicolon)?;
        let condition = self.collect_tokens_until(&Token::Semicolon)?;
        self.expect(&Token::Semicolon)?;
        let update = self.collect_tokens_until(&Token::RParen)?;
        self.expect(&Token::RParen)?;

        self.skip_newlines();
        self.expect(&Token::LBrace)?;
        let body = self.parse_track_body()?;
        self.expect(&Token::RBrace)?;
        let end_span = self.tokens[self.pos.saturating_sub(1)].span.end;

        Ok(TrackStatement::ForLoop {
            init,
            condition,
            update,
            body,
            span_start: start_span,
            span_end: end_span,
        })
    }

    fn collect_tokens_until(&mut self, sentinel: &Token) -> Result<String, ParseError> {
        let mut parts = Vec::new();
        while !self.check(sentinel) && !self.is_at_end() {
            let s = self.advance();
            parts.push(token_to_string(&s.token));
        }
        Ok(parts.join(" "))
    }

    // ── Modifiers ───────────────────────────────────────────

    fn parse_transpose(&mut self) -> Result<Option<Expr>, ParseError> {
        if self.eat(&Token::Caret) {
            self.parse_expr().map(Some)
        } else {
            Ok(None)
        }
    }

    /// Parse optional `*velocity` and `@duration` modifiers.
    fn parse_modifiers(&mut self) -> Result<(Option<f64>, Option<DurationExpr>), ParseError> {
        let velocity = if self.eat(&Token::Star) {
            Some(self.expect_number()?)
        } else {
            None
        };

        let duration = if self.eat(&Token::At) {
            Some(self.parse_simple_duration()?)
        } else {
            None
        };

        Ok((velocity, duration))
    }

    /// Parse a simple duration: `/N` or `N` (no fraction form).
    fn parse_simple_duration(&mut self) -> Result<DurationExpr, ParseError> {
        match self.peek() {
            Token::Slash => {
                self.advance();
                let n = self.expect_number()?;
                Ok(DurationExpr::Inverse(n))
            }
            Token::Number(n) => {
                let number = self.advance();
                // A contiguous @1/8 is a gate. In @1 /8 the spaced slash starts the step.
                if self.check(&Token::Slash) && self.span().start == number.span.end {
                    let slash = self.advance();
                    if let Token::Number(m) = self.peek() {
                        if self.span().start == slash.span.end {
                            self.advance();
                            return Ok(DurationExpr::Fraction(n, m));
                        }
                    }
                    self.pos -= 1;
                }
                Ok(DurationExpr::Beats(n))
            }
            Token::Dot => {
                let mut count = 0;
                while self.eat(&Token::Dot) {
                    count += 1;
                }
                Ok(DurationExpr::Dots(count))
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "duration after @".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    // ── Duration Expressions ────────────────────────────────

    /// Try to parse an optional duration expression (step duration).
    fn try_parse_duration(&mut self) -> Result<Option<DurationExpr>, ParseError> {
        match self.peek() {
            Token::Slash | Token::Number(_) | Token::Dot => Ok(Some(self.parse_duration_expr()?)),
            _ => Ok(None),
        }
    }

    /// Parse a duration expression: `/N`, `N/M`, `N`, or dots.
    fn parse_duration_expr(&mut self) -> Result<DurationExpr, ParseError> {
        match self.peek() {
            Token::Slash => {
                self.advance();
                let n = self.expect_number()?;
                Ok(DurationExpr::Inverse(n))
            }
            Token::Number(n) => {
                self.advance();
                // Check for fraction: N/M
                if self.check(&Token::Slash) {
                    let saved = self.pos;
                    self.advance(); // consume /
                    if let Token::Number(m) = self.peek() {
                        self.advance();
                        Ok(DurationExpr::Fraction(n, m))
                    } else {
                        // Not a fraction, backtrack. The `/` belongs to something else.
                        self.pos = saved;
                        Ok(DurationExpr::Beats(n))
                    }
                } else {
                    Ok(DurationExpr::Beats(n))
                }
            }
            Token::Dot => {
                let mut count = 0;
                while self.eat(&Token::Dot) {
                    count += 1;
                }
                Ok(DurationExpr::Dots(count))
            }
            _ => Err(ParseError::UnexpectedToken {
                expected: "duration expression (/, number, or .)".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    // ── Expressions ─────────────────────────────────────────

    fn parse_call_args(&mut self) -> Result<Vec<Expr>, ParseError> {
        self.parse_expression_list(&Token::RParen, Self::parse_expr)
    }

    fn parse_expression_list<T>(
        &mut self,
        end: &Token,
        parse: fn(&mut Self) -> Result<T, ParseError>,
    ) -> Result<Vec<T>, ParseError> {
        let mut values = Vec::new();
        self.skip_newlines_collecting_comments();
        while !self.check(end) {
            values.push(parse(self)?);
            self.skip_newlines_collecting_comments();
            if !self.eat(&Token::Comma) {
                break;
            }
            self.skip_newlines_collecting_comments();
        }
        Ok(values)
    }

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        match self.peek() {
            Token::Track => {
                self.advance();
                let property = self.parse_dotted_ident_rest("track".into())?;
                Ok(Expr::PropertyAccess { object: "track".into(), property })
            }
            Token::Minus => {
                self.advance();
                Ok(Expr::Number(-self.expect_number()?))
            }
            Token::Number(n) => {
                self.advance();
                // Check for fraction
                if self.check(&Token::Slash) {
                    let saved = self.pos;
                    self.advance();
                    if let Token::Number(m) = self.peek() {
                        self.advance();
                        Ok(Expr::DurationLit(DurationExpr::Fraction(n, m)))
                    } else {
                        self.pos = saved;
                        Ok(Expr::Number(n))
                    }
                } else {
                    Ok(Expr::Number(n))
                }
            }
            Token::StringLit(s) => {
                self.advance();
                Ok(Expr::StringLit(s))
            }
            Token::RegexLit(s) => {
                self.advance();
                Ok(Expr::RegexLit(s))
            }
            Token::Ident(name) => {
                self.advance();
                if self.check(&Token::LParen) {
                    // Function call: Name(args)
                    self.advance(); // consume (
                    let args = self.parse_call_args()?;
                    self.expect(&Token::RParen)?;
                    Ok(Expr::FunctionCall {
                        function: name,
                        args,
                    })
                } else if self.check(&Token::Dot) {
                    let target = self.parse_dotted_ident_rest(name.clone())?;
                    Ok(Expr::PropertyAccess {
                        object: name,
                        property: target,
                    })
                } else {
                    Ok(Expr::Identifier(name))
                }
            }
            Token::LBracket => self.parse_array_expr(),
            Token::LBrace => self.parse_object_expr(),
            _ => Err(ParseError::UnexpectedToken {
                expected: "expression".into(),
                found: self.peek(),
                span: self.span(),
            }),
        }
    }

    fn parse_array_expr(&mut self) -> Result<Expr, ParseError> {
        self.expect(&Token::LBracket)?;
        let items = self.parse_expression_list(&Token::RBracket, Self::parse_expr)?;
        self.expect(&Token::RBracket)?;
        Ok(Expr::Array(items))
    }

    fn parse_object_expr(&mut self) -> Result<Expr, ParseError> {
        self.expect(&Token::LBrace)?;
        let props = self.parse_expression_list(&Token::RBrace, Self::parse_obj_prop)?;
        self.expect(&Token::RBrace)?;
        Ok(Expr::ObjectLit(props))
    }

    fn parse_obj_prop(&mut self) -> Result<(String, Expr), ParseError> {
        let key = match self.peek() {
            Token::Ident(s) | Token::StringLit(s) => {
                self.advance();
                s
            }
            _ => {
                return Err(ParseError::UnexpectedToken {
                    expected: "property name (identifier or string)".into(),
                    found: self.peek(),
                    span: self.span(),
                });
            }
        };
        self.expect(&Token::Colon)?;
        let value = self.parse_expr()?;
        Ok((key, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;

    fn parse(input: &str) -> Result<Program, Box<dyn std::error::Error>> {
        let tokens = Lexer::new(input).tokenize()?;
        let mut parser = Parser::new(tokens);
        Ok(parser.parse_program()?)
    }

    #[test]
    fn test_parse_simple_track_def() {
        let program = parse(
            r#"
track riff(inst) {
    C3 /2
    Eb3 /4
}
"#,
        )
        .unwrap();

        assert_eq!(program.statements.len(), 1);
        match &program.statements[0] {
            Statement::TrackDef { name, params, body, .. } => {
                assert_eq!(name, "riff");
                assert_eq!(params, &["inst"]);
                // Filter out comments
                let notes: Vec<_> = body
                    .iter()
                    .filter(|s| matches!(s, TrackStatement::NoteEvent { .. }))
                    .collect();
                assert_eq!(notes.len(), 2);
            }
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_note_with_modifiers() {
        let program = parse(
            r#"
track t() {
    C2*90@/4 /2
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => match &body[0] {
                TrackStatement::NoteEvent {
                    pitch,
                    velocity,
                    audible_duration,
                    step_duration,
                    ..
                } => {
                    assert_eq!(pitch, "C2");
                    assert_eq!(*velocity, Some(90.0));
                    assert_eq!(*audible_duration, Some(DurationExpr::Inverse(4.0)));
                    assert_eq!(*step_duration, Some(DurationExpr::Inverse(2.0)));
                }
                other => panic!("Expected NoteEvent, got {other:?}"),
            },
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_track_call() {
        let program = parse("riff(lead);").unwrap();
        match &program.statements[0] {
            Statement::TrackCall { name, args, .. } => {
                assert_eq!(name, "riff");
                assert_eq!(args.len(), 1);
            }
            other => panic!("Expected TrackCall, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_track_call_with_modifiers_and_step() {
        let program = parse("drums*96@4(osc) 8;").unwrap();
        match &program.statements[0] {
            Statement::TrackCall {
                name,
                velocity,
                play_duration,
                args,
                step,
                ..
            } => {
                assert_eq!(name, "drums");
                assert_eq!(*velocity, Some(96.0));
                assert_eq!(*play_duration, Some(DurationExpr::Beats(4.0)));
                assert_eq!(args.len(), 1);
                assert_eq!(*step, Some(DurationExpr::Beats(8.0)));
            }
            other => panic!("Expected TrackCall, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_const_decl() {
        let program = parse(r#"const lead = loadPreset("Guitar");"#).unwrap();
        match &program.statements[0] {
            Statement::ConstDecl { name, value, .. } => {
                assert_eq!(name, "lead");
                match value {
                    Expr::FunctionCall { function, args } => {
                        assert_eq!(function, "loadPreset");
                        assert_eq!(args.len(), 1);
                    }
                    other => panic!("Expected FunctionCall, got {other:?}"),
                }
            }
            other => panic!("Expected ConstDecl, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_assignment() {
        let program = parse("song.beatsPerMinute = 160;").unwrap();
        match &program.statements[0] {
            Statement::Assignment { target, value, .. } => {
                assert_eq!(target, "song.beatsPerMinute");
                match value {
                    Expr::Number(n) => assert_eq!(*n, 160.0),
                    other => panic!("Expected Number, got {other:?}"),
                }
            }
            other => panic!("Expected Assignment, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_chord() {
        let program = parse(
            r#"
track t() {
    [C3@2, E3, G3]@1 /2
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => match &body[0] {
                TrackStatement::Chord {
                    notes,
                    audible_duration,
                    step_duration,
                    ..
                } => {
                    assert_eq!(notes.len(), 3);
                    assert_eq!(notes[0].pitch, "C3");
                    assert_eq!(notes[0].audible_duration, Some(DurationExpr::Beats(2.0)));
                    assert_eq!(notes[1].pitch, "E3");
                    assert_eq!(notes[1].audible_duration, None);
                    assert_eq!(*audible_duration, Some(DurationExpr::Beats(1.0)));
                    assert_eq!(*step_duration, Some(DurationExpr::Inverse(2.0)));
                }
                other => panic!("Expected Chord, got {other:?}"),
            },
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rest() {
        let program = parse(
            r#"
track t() {
    C3 /4
    4
    D3 /4
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => {
                assert!(matches!(&body[0], TrackStatement::NoteEvent { pitch, .. } if pitch == "C3"));
                assert!(matches!(&body[1], TrackStatement::Rest { duration: DurationExpr::Beats(n), .. } if *n == 4.0));
                assert!(matches!(&body[2], TrackStatement::NoteEvent { pitch, .. } if pitch == "D3"));
            }
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_note_step_dot_and_standalone_dot_are_distinct() {
        let program = parse("track t() { C4 . D4\n. }").unwrap();
        let Statement::TrackDef { body, .. } = &program.statements[0] else {
            panic!("Expected track definition");
        };
        assert!(matches!(&body[0], TrackStatement::NoteEvent {
            pitch, step_duration: Some(DurationExpr::Dots(1)), ..
        } if pitch == "C4"));
        assert!(matches!(&body[1], TrackStatement::NoteEvent {
            pitch, step_duration: None, ..
        } if pitch == "D4"));
        assert!(matches!(&body[2], TrackStatement::Rest {
            duration: DurationExpr::Dots(1), ..
        }));
    }

    #[test]
    fn test_parse_for_loop() {
        let program = parse(
            r#"
track t() {
    for (let i = 0; i < 2; i ++) {
        Eb3 /8
        F3 /8
    }
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => match &body[0] {
                TrackStatement::ForLoop {
                    init,
                    condition,
                    update,
                    body,
                    ..
                } => {
                    assert!(init.contains("let"));
                    assert!(condition.contains("<"));
                    assert!(update.contains("++"));
                    let notes: Vec<_> = body
                        .iter()
                        .filter(|s| matches!(s, TrackStatement::NoteEvent { .. }))
                        .collect();
                    assert_eq!(notes.len(), 2);
                }
                other => panic!("Expected ForLoop, got {other:?}"),
            },
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_fraction_duration() {
        let program = parse(
            r#"
track t() {
    track.duration = 1/4;
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => match &body[0] {
                TrackStatement::Assignment { target, value, .. } => {
                    assert_eq!(target, "track.duration");
                    match value {
                        Expr::DurationLit(DurationExpr::Fraction(n, m)) => {
                            assert_eq!(*n, 1.0);
                            assert_eq!(*m, 4.0);
                        }
                        other => panic!("Expected Fraction, got {other:?}"),
                    }
                }
                other => panic!("Expected Assignment, got {other:?}"),
            },
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_dot_shorthand() {
        let program = parse(
            r#"
track t() {
    C3 .
    D3 ..
}
"#,
        )
        .unwrap();

        match &program.statements[0] {
            Statement::TrackDef { body, .. } => {
                match &body[0] {
                    TrackStatement::NoteEvent { step_duration, .. } => {
                        assert_eq!(*step_duration, Some(DurationExpr::Dots(1)));
                    }
                    other => panic!("Expected NoteEvent, got {other:?}"),
                }
                match &body[1] {
                    TrackStatement::NoteEvent { step_duration, .. } => {
                        assert_eq!(*step_duration, Some(DurationExpr::Dots(2)));
                    }
                    other => panic!("Expected NoteEvent, got {other:?}"),
                }
            }
            other => panic!("Expected TrackDef, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_full_program() {
        let input = r#"
const lead = loadPreset("Guitar");
song.beatsPerMinute = 160;

riff(lead);
drums*96@4() 8;

track riff(instrument) {
    track.instrument = instrument;
    track.duration = 1/4;
    C3 /2
    C2*90@/4 /2
    [C3@2, E3, G3]@1 /2
    for (let i = 0; i < 2; i ++) {
        Eb3 /8
    }
}
"#;
        let program = parse(input).unwrap();
        // ConstDecl, Assignment, TrackCall, TrackCall, TrackDef
        let non_comment: Vec<_> = program
            .statements
            .iter()
            .filter(|s| !matches!(s, Statement::Comment(_)))
            .collect();
        assert_eq!(non_comment.len(), 5);
    }
}
