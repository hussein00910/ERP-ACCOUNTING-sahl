-- Exporting reports as PDF or Excel files is its own permission: reading a
-- report on screen (`reports.read`) does not imply taking a copy of it away.
INSERT INTO role_permissions (role_id, permission)
SELECT id, 'reports.export' FROM roles WHERE name IN ('admin', 'accountant');
