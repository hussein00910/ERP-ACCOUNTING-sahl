-- Reading the audit log is its own permission, granted to admin only.
INSERT INTO role_permissions (role_id, permission)
SELECT id, 'audit.read' FROM roles WHERE name = 'admin';
