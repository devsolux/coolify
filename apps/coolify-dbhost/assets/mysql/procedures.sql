-- Managed by coolify-dbhost. Account management for projects.
--
-- No project account holds CREATE USER or GRANT OPTION. CREATE USER is global, and MySQL matches database privileges by
-- user name and host pattern: an account that may create accounts could create 'other'@'10.%' and inherit the rights of
-- 'other'@'%'. These procedures run with the rights of a locked account and check who calls them.
--
--   CALL managed.create_account(account, password, database, rights)   new or existing own account, password set again;
--        password NULL = generated. Returns account, password, database. The text of a statement may end up in the slow
--        query log, so a generated password is the safer choice.
--   CALL managed.grant_rights(account, database, rights)
--   CALL managed.revoke_rights(account, database)
--   CALL managed.drop_account(account)
--
-- rights: data (SELECT, INSERT, UPDATE, DELETE), read (SELECT, SHOW VIEW), all (every database privilege)

DELIMITER $$

DROP PROCEDURE IF EXISTS managed.check_request$$
CREATE DEFINER = 'deployer_accounts'@'localhost' PROCEDURE managed.check_request(
  IN p_account VARCHAR(64) CHARACTER SET utf8mb4, IN p_database VARCHAR(64) CHARACTER SET utf8mb4, OUT p_project VARCHAR(24) CHARACTER SET utf8mb4)
  READS SQL DATA SQL SECURITY DEFINER
BEGIN
  DECLARE v_database VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;
  DECLARE v_prefix VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;
  DECLARE v_owner VARCHAR(24) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;
  -- A transaction the caller left open would let the reads below see managed.accounts and mysql.user as they were
  -- when it started, before an account was dropped and its name went to a new project. Every procedure ends it
  -- anyway with its CREATE USER, GRANT, REVOKE or DROP USER; here it ends before anything is read.
  COMMIT;
  SET p_project = NULL;
  -- USER() is the account that signed in, not the definer.
  SELECT name, database_name, database_prefix INTO p_project, v_database, v_prefix
    FROM managed.projects WHERE account = CONVERT(SUBSTRING_INDEX(USER(), '@', 1) USING utf8mb4) COLLATE utf8mb4_bin;
  IF p_project IS NULL THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: this account belongs to no project';
  END IF;
  IF p_account IS NULL OR NOT REGEXP_LIKE(p_account, '^[a-z][a-z0-9_]{1,31}$', 'c') THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: an account name has 2 to 32 lower-case letters, digits and underscores';
  END IF;
  SELECT project INTO v_owner FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin;
  IF v_owner IS NOT NULL AND v_owner <> p_project COLLATE utf8mb4_bin THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: the account name is not available';
  END IF;
  IF v_owner IS NULL AND EXISTS (SELECT 1 FROM mysql.user WHERE User = CONVERT(p_account USING utf8mb3) COLLATE utf8mb3_bin) THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: the account name is not available';
  END IF;
  IF p_database IS NOT NULL THEN
    IF NOT REGEXP_LIKE(p_database, '^[a-z0-9_]{1,64}$', 'c') OR NOT (p_database COLLATE utf8mb4_bin = v_database
       OR (v_prefix <> '' AND CHAR_LENGTH(p_database) > CHAR_LENGTH(v_prefix) AND LEFT(p_database, CHAR_LENGTH(v_prefix)) COLLATE utf8mb4_bin = v_prefix)) THEN
      SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: the database does not belong to this project';
    END IF;
  END IF;
END$$

DROP FUNCTION IF EXISTS managed.rights_list$$
CREATE DEFINER = 'deployer_accounts'@'localhost' FUNCTION managed.rights_list(p_rights VARCHAR(8) CHARACTER SET utf8mb4) RETURNS VARCHAR(400) CHARACTER SET utf8mb4
  DETERMINISTIC NO SQL SQL SECURITY DEFINER
BEGIN
  RETURN CASE p_rights
    WHEN 'data' THEN 'SELECT, INSERT, UPDATE, DELETE'
    WHEN 'read' THEN 'SELECT, SHOW VIEW'
    WHEN 'all' THEN 'SELECT, INSERT, UPDATE, DELETE, CREATE, ALTER, DROP, INDEX, REFERENCES, CREATE TEMPORARY TABLES, LOCK TABLES, CREATE VIEW, SHOW VIEW, CREATE ROUTINE, ALTER ROUTINE, EXECUTE, EVENT, TRIGGER'
  END;
END$$

DROP PROCEDURE IF EXISTS managed.create_account$$
CREATE DEFINER = 'deployer_accounts'@'localhost' PROCEDURE managed.create_account(
  IN p_account VARCHAR(64) CHARACTER SET utf8mb4, IN p_password VARCHAR(128) CHARACTER SET utf8mb4,
  IN p_database VARCHAR(64) CHARACTER SET utf8mb4, IN p_rights VARCHAR(8) CHARACTER SET utf8mb4)
  MODIFIES SQL DATA SQL SECURITY DEFINER
BEGIN
  DECLARE v_project VARCHAR(24) CHARACTER SET utf8mb4;
  DECLARE v_password VARCHAR(128) CHARACTER SET utf8mb4;
  DECLARE v_rights VARCHAR(400) CHARACTER SET utf8mb4;
  DECLARE v_owned BOOLEAN DEFAULT FALSE;
  DECLARE EXIT HANDLER FOR SQLEXCEPTION
  BEGIN
    SET @managed_statement = NULL;
    RESIGNAL;
  END;
  -- ER_CANNOT_USER: the CREATE USER of a new name found it taken.
  DECLARE EXIT HANDLER FOR 1396
  BEGIN
    SET @managed_statement = NULL;
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: the account name is not available';
  END;
  SET v_rights = managed.rights_list(p_rights);
  IF v_rights IS NULL THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: rights are data, read or all'; END IF;
  IF p_database IS NULL THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: a database is required'; END IF;
  IF p_password IS NOT NULL AND NOT REGEXP_LIKE(p_password, '^[[:graph:]]{12,100}$') THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: a password has 12 to 100 printable characters';
  END IF;
  CALL managed.check_request(p_account, p_database, v_project);
  SET v_password = COALESCE(p_password, LOWER(HEX(RANDOM_BYTES(20))));
  SET v_owned = EXISTS (SELECT 1 FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin AND project = v_project COLLATE utf8mb4_bin);
  IF v_owned THEN
    -- An account of this project: made again if it went missing.
    SET @managed_statement = CONCAT('CREATE USER IF NOT EXISTS ', QUOTE(p_account), '@''%'' IDENTIFIED BY ', QUOTE(v_password), ' REQUIRE SSL');
  ELSE
    -- A new name. CREATE USER without IF NOT EXISTS decides between everyone who wants it at the same time, the
    -- creation of a new project's own account included, which coolify-dbhost makes the same way: the name is claimed
    -- only after the account was created here, so an account somebody else created is never taken over.
    SET @managed_statement = CONCAT('CREATE USER ', QUOTE(p_account), '@''%'' IDENTIFIED BY ', QUOTE(v_password), ' REQUIRE SSL');
  END IF;
  PREPARE managed_prepared FROM @managed_statement;
  EXECUTE managed_prepared;
  IF NOT v_owned THEN
    INSERT INTO managed.accounts (account, project) VALUES (p_account, v_project);
  END IF;
  SET @managed_statement = CONCAT('ALTER USER ', QUOTE(p_account), '@''%'' IDENTIFIED BY ', QUOTE(v_password), ' REQUIRE SSL');
  PREPARE managed_prepared FROM @managed_statement;
  EXECUTE managed_prepared;
  SET @managed_statement = CONCAT('GRANT ', v_rights, ' ON `', REPLACE(p_database, '_', '\\_'), '`.* TO ', QUOTE(p_account), '@''%''');
  PREPARE managed_prepared FROM @managed_statement;
  EXECUTE managed_prepared;
  DEALLOCATE PREPARE managed_prepared;
  SET @managed_statement = NULL;
  SELECT p_account AS account, v_password AS password, p_database AS `database`;
END$$

DROP PROCEDURE IF EXISTS managed.grant_rights$$
CREATE DEFINER = 'deployer_accounts'@'localhost' PROCEDURE managed.grant_rights(
  IN p_account VARCHAR(64) CHARACTER SET utf8mb4, IN p_database VARCHAR(64) CHARACTER SET utf8mb4, IN p_rights VARCHAR(8) CHARACTER SET utf8mb4)
  MODIFIES SQL DATA SQL SECURITY DEFINER
BEGIN
  DECLARE v_project VARCHAR(24) CHARACTER SET utf8mb4;
  DECLARE v_rights VARCHAR(400) CHARACTER SET utf8mb4;
  SET v_rights = managed.rights_list(p_rights);
  IF v_rights IS NULL THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: rights are data, read or all'; END IF;
  IF p_database IS NULL THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: a database is required'; END IF;
  CALL managed.check_request(p_account, p_database, v_project);
  IF NOT EXISTS (SELECT 1 FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin) THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: the account does not exist';
  END IF;
  SET @managed_statement = CONCAT('GRANT ', v_rights, ' ON `', REPLACE(p_database, '_', '\\_'), '`.* TO ', QUOTE(p_account), '@''%''');
  PREPARE managed_prepared FROM @managed_statement;
  EXECUTE managed_prepared;
  DEALLOCATE PREPARE managed_prepared;
  SET @managed_statement = NULL;
END$$

DROP PROCEDURE IF EXISTS managed.revoke_rights$$
CREATE DEFINER = 'deployer_accounts'@'localhost' PROCEDURE managed.revoke_rights(
  IN p_account VARCHAR(64) CHARACTER SET utf8mb4, IN p_database VARCHAR(64) CHARACTER SET utf8mb4)
  MODIFIES SQL DATA SQL SECURITY DEFINER
BEGIN
  DECLARE v_project VARCHAR(24) CHARACTER SET utf8mb4;
  IF p_database IS NULL THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'managed: a database is required'; END IF;
  CALL managed.check_request(p_account, p_database, v_project);
  IF EXISTS (SELECT 1 FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin) THEN
    SET @managed_statement = CONCAT('REVOKE IF EXISTS ', managed.rights_list('all'), ' ON `', REPLACE(p_database, '_', '\\_'), '`.* FROM ', QUOTE(p_account), '@''%'' IGNORE UNKNOWN USER');
    PREPARE managed_prepared FROM @managed_statement;
    EXECUTE managed_prepared;
    DEALLOCATE PREPARE managed_prepared;
    SET @managed_statement = NULL;
  END IF;
END$$

DROP PROCEDURE IF EXISTS managed.drop_account$$
CREATE DEFINER = 'deployer_accounts'@'localhost' PROCEDURE managed.drop_account(IN p_account VARCHAR(64) CHARACTER SET utf8mb4)
  MODIFIES SQL DATA SQL SECURITY DEFINER
BEGIN
  DECLARE v_project VARCHAR(24) CHARACTER SET utf8mb4;
  CALL managed.check_request(p_account, NULL, v_project);
  IF EXISTS (SELECT 1 FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin) THEN
    SET @managed_statement = CONCAT('DROP USER IF EXISTS ', QUOTE(p_account), '@''%''');
    PREPARE managed_prepared FROM @managed_statement;
    EXECUTE managed_prepared;
    DEALLOCATE PREPARE managed_prepared;
    SET @managed_statement = NULL;
    DELETE FROM managed.accounts WHERE account = p_account COLLATE utf8mb4_bin;
  END IF;
END$$

DELIMITER ;
